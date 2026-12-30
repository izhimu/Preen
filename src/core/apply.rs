//! Instant non-destructive in-place apply engine (`core::apply`), host Agent scanner, drift
//! detector, and safe dry-run / execute Auto-Configuration engine across all 17 supported Agents.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::Serialize;

use crate::{
    adapters::{ReadMcpServer, adapter_for},
    core::{
        model::{
            AgentId, AgentScope, AutoConfigAssetKind, AutoConfigConflict, AutoConfigureOptions,
            AutoConfigurePlan, AutoConfigureReport, ConflictStrategy, DetectionStatus,
            ManagedMountRecord, McpDriftItem, McpDriftKind, McpServerEntry, McpTransport,
            MountDriftStatus, PlannedAction, PlannedActionKind, SkillDriftItem, SkillEntry,
            SkillTarget,
        },
        registry::{OwnershipLedger, PreenConfig},
        skill_catalog::compute_skill_content_hash,
        skill_store::{
            BUILTIN_PREEN_SKILL_ID, import_local_skill_dir, materialize_builtin_preen_skill,
            migrate_legacy_store_skills, refresh_git_skill_files, remove_stored_skill,
            resolve_skill_entry_dir,
        },
        skill_sync::{
            AdoptMode, adopt_external_skill, backup_skill_dir, detect_skill_drift,
            is_identical_skill_dir_collision, is_owned_in_ledger, reconcile_skill_drift_scoped,
            refresh_copied_mounts_for_skill, set_skill_target_enabled,
        },
    },
    platform::{
        AppliedMountKind, PreenPaths, latest_backup_for, mount_skill_directory,
        validate_safe_mcp_key, validate_safe_slug,
    },
};

#[derive(Clone, Debug, Serialize)]
pub struct AgentScanSummary {
    pub agent: AgentId,
    pub display_name: &'static str,
    pub detected: bool,
    pub detection_status: DetectionStatus,
    pub config_path: PathBuf,
    pub detected_hosts: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_dir: Option<PathBuf>,
    pub managed_skills: Vec<String>,
    pub unmanaged_skills: Vec<String>,
    pub managed_mcps: Vec<String>,
    pub unmanaged_mcps: Vec<String>,
    pub disabled_mcps: Vec<String>,
    pub drifted_skills: Vec<SkillDriftItem>,
    pub drifted_mcps: Vec<McpDriftItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
    pub has_backup: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct HostScanReport {
    pub agents: Vec<AgentScanSummary>,
    pub imported_skills: Vec<String>,
    pub imported_mcps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_conflicts: Vec<AutoConfigConflict>,
    pub total_unmanaged: usize,
    pub total_drifted_skills: usize,
    pub total_drifted_mcps: usize,
    pub total_parse_errors: usize,
}

impl HostScanReport {
    /// Total items needing user attention (unmanaged assets + drifted mounts/MCPs + parse errors).
    pub fn pending_attention_count(&self) -> usize {
        self.total_unmanaged
            + self.total_drifted_skills
            + self.total_drifted_mcps
            + self.total_parse_errors
    }

    /// Set of all currently detected (configured or installed) Agents.
    pub fn detected_agent_set(&self) -> BTreeSet<AgentId> {
        self.agents
            .iter()
            .filter(|a| a.detected)
            .map(|a| a.agent)
            .collect()
    }
}

/// Immediately enables or disables a Skill across one or more target Agents.
pub fn set_skill_agents_enabled(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    skill_id: &str,
    agents: &BTreeSet<AgentId>,
    enabled: bool,
) -> Result<()> {
    validate_safe_slug(skill_id)?;
    if !config.skills.contains_key(skill_id) {
        bail!("未找到已纳管的技能 `{skill_id}`");
    }

    let policy = config.settings.mount_policy;
    let mut mutated_any = false;
    for &agent in agents {
        if enabled && !agent.supports_skills() {
            if mutated_any {
                let _ = ledger.save(paths);
                let _ = config.save(paths);
            }
            bail!(
                "客户端 `{}` 不支持本地 Skills 目录挂载",
                agent.display_name()
            );
        }
        if !agent.supports_skills() {
            continue;
        }
        if let Err(err) = set_skill_target_enabled(
            paths,
            &mut config.skills,
            &config.skill_sources,
            &mut ledger.skill_mounts,
            &mut ledger.managed_skills,
            policy,
            skill_id,
            SkillTarget::Agent(agent),
            enabled,
        ) {
            if mutated_any {
                let _ = ledger.save(paths);
                let _ = config.save(paths);
            }
            return Err(err);
        }
        mutated_any = true;
    }

    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Immediately enables or disables a Skill across the Universal (`~/.agents/skills`) target and
/// a complete desired set of Agent targets, skipping MCP-only clients with clear warnings.
pub fn set_skill_targets(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    skill_id: &str,
    universal: bool,
    agents: BTreeSet<AgentId>,
) -> Result<Vec<String>> {
    validate_safe_slug(skill_id)?;
    let entry_snapshot = config
        .skills
        .get(skill_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的技能 `{skill_id}`"))?;

    let policy = config.settings.mount_policy;
    let mut warnings = Vec::new();

    // 1. Reconcile Universal target (`~/.agents/skills`)
    if universal != entry_snapshot.universal
        || (universal && !ledger.owns_skill_target(SkillTarget::Universal, skill_id))
    {
        set_skill_target_enabled(
            paths,
            &mut config.skills,
            &config.skill_sources,
            &mut ledger.skill_mounts,
            &mut ledger.managed_skills,
            policy,
            skill_id,
            SkillTarget::Universal,
            universal,
        )?;
    }

    // 2. Partition desired agents by skill capability
    let mut desired_supported = BTreeSet::new();
    for agent in agents {
        if agent.supports_skills() {
            desired_supported.insert(agent);
        } else {
            warnings.push(format!(
                "{} 为纯 MCP 客户端，不支持 Skills 目录挂载，已自动跳过",
                agent.display_name()
            ));
        }
    }

    // 3. Enable requested agents
    for &agent in &desired_supported {
        if !entry_snapshot.agents.contains(&agent) || !ledger.owns_skill(agent, skill_id) {
            set_skill_target_enabled(
                paths,
                &mut config.skills,
                &config.skill_sources,
                &mut ledger.skill_mounts,
                &mut ledger.managed_skills,
                policy,
                skill_id,
                SkillTarget::Agent(agent),
                true,
            )?;
        }
    }

    // 4. Disable previously enabled agents no longer in desired set
    let mut to_disable: BTreeSet<AgentId> = entry_snapshot
        .agents
        .difference(&desired_supported)
        .copied()
        .collect();
    for agent in AgentId::ALL {
        if !desired_supported.contains(&agent) && ledger.owns_skill(agent, skill_id) {
            to_disable.insert(agent);
        }
    }
    for agent in to_disable {
        if !agent.supports_skills() {
            ledger.unrecord_skill(agent, skill_id);
            if let Some(entry) = config.skills.get_mut(skill_id) {
                entry.agents.remove(&agent);
            }
            continue;
        }
        set_skill_target_enabled(
            paths,
            &mut config.skills,
            &config.skill_sources,
            &mut ledger.skill_mounts,
            &mut ledger.managed_skills,
            policy,
            skill_id,
            SkillTarget::Agent(agent),
            false,
        )?;
    }

    ledger.save(paths)?;
    config.save(paths)?;
    Ok(warnings)
}

/// Unmounts a Skill from Universal and all enabled/owned Agents and removes it from `preen.toml`.
pub fn delete_managed_skill(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    skill_id: &str,
    delete_store_files: bool,
) -> Result<()> {
    validate_safe_slug(skill_id)?;
    let Some(entry) = config.skills.get(skill_id).cloned() else {
        bail!("未找到已纳管的技能 `{skill_id}`");
    };
    let policy = config.settings.mount_policy;

    if entry.universal || ledger.owns_skill_target(SkillTarget::Universal, skill_id) {
        let _ = set_skill_target_enabled(
            paths,
            &mut config.skills,
            &config.skill_sources,
            &mut ledger.skill_mounts,
            &mut ledger.managed_skills,
            policy,
            skill_id,
            SkillTarget::Universal,
            false,
        );
    }

    let mut target_agents = entry.agents.clone();
    for agent in AgentId::ALL {
        if ledger.owns_skill(agent, skill_id) {
            target_agents.insert(agent);
        }
    }
    for agent in target_agents {
        if agent.supports_skills() {
            let _ = set_skill_target_enabled(
                paths,
                &mut config.skills,
                &config.skill_sources,
                &mut ledger.skill_mounts,
                &mut ledger.managed_skills,
                policy,
                skill_id,
                SkillTarget::Agent(agent),
                false,
            );
        }
        ledger.unrecord_skill(agent, skill_id);
    }

    let is_in_preen_store = match &entry.source {
        crate::core::model::SkillSource::Git { .. } => true,
        crate::core::model::SkillSource::Local { path } => {
            let resolved = paths.resolve_skill_source_dir(path);
            paths.is_within_managed_skills_store(&resolved)
        }
        crate::core::model::SkillSource::ExternalDir { .. } => false,
    };

    config.skills.remove(skill_id);
    if delete_store_files && is_in_preen_store {
        remove_stored_skill(paths, skill_id)?;
    }
    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Pulls the latest upstream commit for a Git-backed Skill and refreshes any copied Agent/Universal mounts.
pub fn update_managed_git_skill(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    skill_id: &str,
) -> Result<Option<String>> {
    validate_safe_slug(skill_id)?;
    let mut entry = config
        .skills
        .get(skill_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的技能 `{skill_id}`"))?;
    let updated_sha = refresh_git_skill_files(paths, skill_id, &mut entry)?;
    if updated_sha.is_some() {
        let (_, fresh_cfg, fresh_ledger) =
            crate::core::registry::with_locked_registry_and_ledger(paths, |cfg, led| {
                let policy = cfg.settings.mount_policy;
                cfg.skills.insert(skill_id.to_owned(), entry);
                let _ = refresh_copied_mounts_for_skill(
                    paths,
                    &cfg.skills,
                    &cfg.skill_sources,
                    &mut led.skill_mounts,
                    &mut led.managed_skills,
                    policy,
                    skill_id,
                )?;
                Ok(())
            })?;
        *config = fresh_cfg;
        *ledger = fresh_ledger;
    }
    Ok(updated_sha)
}

/// Result summary of consolidating one or more external/symlinked Skills into the standard
/// `~/.agents/skills/<id>` store.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ConsolidateSkillReport {
    pub migrated_skills: Vec<String>,
    pub skipped_already_in_store: Vec<String>,
    pub relinked_agent_mounts: usize,
}

/// Consolidates a managed Skill whose files currently live outside `~/.agents/skills` (or where
/// `~/.agents/skills/<id>` is an external symlink such as `~/.skillshub/<id>`) into a standalone
/// materialized directory inside `~/.agents/skills/<id>`, updating `source` to
/// `SkillSource::Local { path: "skills/<id>" }` and re-pointing all enabled Agent mounts cleanly
/// without touching the original external source folder.
pub fn consolidate_skill_to_standard_store(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    skill_id: &str,
) -> Result<bool> {
    validate_safe_slug(skill_id)?;
    let Some(existing_entry) = config.skills.get(skill_id).cloned() else {
        bail!("未找到已纳管的技能 `{skill_id}`");
    };
    let old_source_dir =
        resolve_skill_entry_dir(paths, skill_id, &existing_entry, &config.skill_sources);
    if paths.is_materialized_in_standard_skills_store(&old_source_dir) {
        return Ok(false);
    }
    let old_canon = fs::canonicalize(&old_source_dir).with_context(|| {
        format!(
            "技能 `{skill_id}` 的源目录不存在或无法访问：{}",
            old_source_dir.display()
        )
    })?;

    // Copy files into `<skills_store_dir>/<skill_id>` (atomically replacing any symlink at `~/.agents/skills/<skill_id>`)
    let (_imported_id, mut imported_entry) = import_local_skill_dir(
        paths,
        &old_canon,
        Some(skill_id),
        existing_entry.tags.clone(),
    )?;
    imported_entry.agents = existing_entry.agents.clone();
    imported_entry.universal = true;
    if existing_entry.description.is_some() {
        imported_entry.description = existing_entry.description.clone();
    }
    if existing_entry.source.is_git() {
        // Preserve Git upstream metadata if it was a Git skill living in legacy store
        imported_entry.source = existing_entry.source.clone();
    }

    // Because `<skills_store_dir>/<skill_id>` is now the authoritative real directory in `~/.agents/skills`,
    // remove any stale Universal symlink record from ledger so disabling never deletes the store dir.
    ledger.remove_skill_mount(SkillTarget::Universal, skill_id);

    let new_store_dir = paths.skills_store_dir().join(skill_id);
    let new_canon = fs::canonicalize(&new_store_dir).unwrap_or(new_store_dir);
    let new_hash = compute_skill_content_hash(&new_canon)?;
    let policy = config.settings.mount_policy;

    // Re-point any enabled Agent mounts (or symlinks that previously pointed to `old_canon`) to `new_canon`
    for &agent in &imported_entry.agents {
        if !agent.supports_skills() || !adapter_for(agent).is_detected(paths) {
            continue;
        }
        let Some(agent_skills_dir) = adapter_for(agent).skills_dir(paths) else {
            continue;
        };
        let target_path = agent_skills_dir.join(skill_id);
        let ledger_owned = ledger.owns_skill(agent, skill_id);
        let points_to_old_or_new = fs::symlink_metadata(&target_path)
            .ok()
            .filter(crate::platform::is_link_or_junction)
            .and_then(|_| fs::canonicalize(&target_path).ok())
            .is_some_and(|c| c == old_canon || c == new_canon);
        let can_replace =
            fs::symlink_metadata(&target_path).is_err() || ledger_owned || points_to_old_or_new;
        if can_replace
            && let Ok(kind) =
                mount_skill_directory(&new_canon, &target_path, skill_id, policy, true)
        {
            ledger.record_skill_mount(
                SkillTarget::Agent(agent),
                skill_id,
                ManagedMountRecord {
                    mount_kind: kind,
                    source_dir: new_canon.clone(),
                    content_hash: new_hash.clone(),
                    updated_at: Utc::now(),
                },
            );
        }
    }

    config.skills.insert(skill_id.to_owned(), imported_entry);
    ledger.save(paths)?;
    config.save(paths)?;
    Ok(true)
}

/// Consolidates all eligible external/symlinked managed Skills into `~/.agents/skills/<id>`.
pub fn consolidate_all_external_skills_to_store(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
) -> Result<ConsolidateSkillReport> {
    let ids: Vec<String> = config.skills.keys().cloned().collect();
    let mut rep = ConsolidateSkillReport::default();
    for id in ids {
        if consolidate_skill_to_standard_store(paths, config, ledger, &id)? {
            rep.relinked_agent_mounts +=
                config.skills.get(&id).map(|e| e.agents.len()).unwrap_or(0);
            rep.migrated_skills.push(id);
        } else {
            rep.skipped_already_in_store.push(id);
        }
    }
    Ok(rep)
}

/// Installs or updates the official built-in `preen` Skill inside `~/.agents/skills/preen/SKILL.md`,
/// registers it in `config.skills["preen"]`, preserves any already-enabled target clients,
/// optionally enables it across all detected skill-capable clients, and refreshes copied mounts.
pub fn install_or_update_builtin_preen_skill(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    enable_detected: bool,
) -> Result<(PathBuf, BTreeSet<AgentId>)> {
    let existing = config.skills.get(BUILTIN_PREEN_SKILL_ID).cloned();
    let (md_path, mut new_entry) = materialize_builtin_preen_skill(paths)?;
    let mut target_agents = existing.map(|e| e.agents).unwrap_or_default();

    if enable_detected {
        for agent in AgentId::ALL {
            if agent.supports_skills() && adapter_for(agent).is_detected(paths) {
                target_agents.insert(agent);
            }
        }
    }

    config
        .skills
        .insert(BUILTIN_PREEN_SKILL_ID.to_string(), new_entry.clone());
    ledger.remove_skill_mount(SkillTarget::Universal, BUILTIN_PREEN_SKILL_ID);

    if !target_agents.is_empty() {
        let _ = set_skill_targets(
            paths,
            config,
            ledger,
            BUILTIN_PREEN_SKILL_ID,
            true,
            target_agents,
        )?;
    } else {
        config.save(paths)?;
        ledger.save(paths)?;
    }

    let _ = refresh_copied_mounts_for_skill(
        paths,
        &config.skills,
        &config.skill_sources,
        &mut ledger.skill_mounts,
        &mut ledger.managed_skills,
        config.settings.mount_policy,
        BUILTIN_PREEN_SKILL_ID,
    );
    let _ = ledger.save(paths);

    new_entry = config
        .skills
        .get(BUILTIN_PREEN_SKILL_ID)
        .cloned()
        .unwrap_or(new_entry);
    Ok((md_path, new_entry.agents))
}

/// Adds or updates a managed MCP server definition and immediately synchronizes all affected Agents.
pub fn upsert_managed_mcp(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    server_id: &str,
    mut new_entry: McpServerEntry,
) -> Result<()> {
    let server_id = validate_safe_mcp_key(server_id)?;
    new_entry.validate()?;
    let retention = config.settings.backup_retention;
    let prev_agents = config
        .mcp_servers
        .get(server_id)
        .map(|e| e.agents.clone())
        .unwrap_or_default();

    // Filter out unsupported agents (e.g. legacy SSE on Codex / Antigravity / Pi) cleanly
    let mut applied_agents = BTreeSet::new();
    for &agent in &new_entry.agents {
        if !agent.supports_mcp()
            || (new_entry.transport == McpTransport::Sse && !agent.supports_sse())
        {
            continue;
        }
        adapter_for(agent).upsert_or_remove_mcp(paths, server_id, Some(&new_entry), retention)?;
        ledger.record_mcp(agent, server_id);
        applied_agents.insert(agent);
    }
    new_entry.agents = applied_agents;

    // Remove from any previously enabled Agents that were unchecked
    for &removed_agent in prev_agents.difference(&new_entry.agents) {
        if ledger.owns_mcp(removed_agent, server_id) || prev_agents.contains(&removed_agent) {
            adapter_for(removed_agent).upsert_or_remove_mcp(paths, server_id, None, retention)?;
            ledger.unrecord_mcp(removed_agent, server_id);
        }
    }

    config.mcp_servers.insert(server_id.to_owned(), new_entry);
    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Immediately enables or disables an existing managed MCP server across one or more target Agents.
pub fn set_mcp_agents_enabled(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    server_id: &str,
    agents: &BTreeSet<AgentId>,
    enabled: bool,
) -> Result<()> {
    let server_id = validate_safe_mcp_key(server_id)?;
    let retention = config.settings.backup_retention;
    let entry_snapshot = config
        .mcp_servers
        .get(server_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的 MCP 服务 `{server_id}`"))?;

    let mut mutated_any = false;
    for &agent in agents {
        let adapter = adapter_for(agent);
        if enabled {
            if !agent.supports_mcp() {
                if mutated_any {
                    let _ = ledger.save(paths);
                    let _ = config.save(paths);
                }
                bail!("客户端 `{}` 不支持 MCP 服务", agent.display_name());
            }
            if entry_snapshot.transport == McpTransport::Sse && !agent.supports_sse() {
                if mutated_any {
                    let _ = ledger.save(paths);
                    let _ = config.save(paths);
                }
                bail!(
                    "客户端 `{}` 不支持旧版 HTTP SSE 协议（请改用 Streamable HTTP 或 Stdio 桥接）",
                    agent.display_name()
                );
            }
            if let Err(err) =
                adapter.upsert_or_remove_mcp(paths, server_id, Some(&entry_snapshot), retention)
            {
                if mutated_any {
                    let _ = ledger.save(paths);
                    let _ = config.save(paths);
                }
                return Err(err);
            }
            ledger.record_mcp(agent, server_id);
            if let Some(entry) = config.mcp_servers.get_mut(server_id) {
                entry.agents.insert(agent);
            }
            mutated_any = true;
        } else {
            let owned = ledger.owns_mcp(agent, server_id) || entry_snapshot.agents.contains(&agent);
            if owned
                && let Err(err) = adapter.upsert_or_remove_mcp(paths, server_id, None, retention)
            {
                if mutated_any {
                    let _ = ledger.save(paths);
                    let _ = config.save(paths);
                }
                return Err(err);
            }
            ledger.unrecord_mcp(agent, server_id);
            if let Some(entry) = config.mcp_servers.get_mut(server_id) {
                entry.agents.remove(&agent);
            }
            mutated_any = true;
        }
    }

    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Batch-sets the exact enabled Agent set for a managed MCP server (powers "Apply to All Detected"
/// and "Disable All"), skipping incompatible transports with human-readable warnings.
pub fn set_mcp_agents(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    mcp_id: &str,
    agents: BTreeSet<AgentId>,
) -> Result<Vec<String>> {
    let mcp_id = validate_safe_mcp_key(mcp_id)?;
    let entry_snapshot = config
        .mcp_servers
        .get(mcp_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的 MCP 服务 `{mcp_id}`"))?;

    let retention = config.settings.backup_retention;
    let mut warnings = Vec::new();
    let mut desired_supported = BTreeSet::new();

    for agent in agents {
        if !agent.supports_mcp() {
            warnings.push(format!("{} 不支持 MCP 配置，已跳过", agent.display_name()));
            continue;
        }
        if entry_snapshot.transport == McpTransport::Sse && !agent.supports_sse() {
            warnings.push(format!(
                "{} 不支持旧版 SSE 协议，已跳过 MCP `{mcp_id}`",
                agent.display_name()
            ));
            continue;
        }
        desired_supported.insert(agent);
    }

    for &agent in &desired_supported {
        adapter_for(agent).upsert_or_remove_mcp(paths, mcp_id, Some(&entry_snapshot), retention)?;
        ledger.record_mcp(agent, mcp_id);
        if let Some(entry) = config.mcp_servers.get_mut(mcp_id) {
            entry.agents.insert(agent);
        }
    }

    let mut to_remove: BTreeSet<AgentId> = entry_snapshot
        .agents
        .difference(&desired_supported)
        .copied()
        .collect();
    for agent in AgentId::ALL {
        if !desired_supported.contains(&agent) && ledger.owns_mcp(agent, mcp_id) {
            to_remove.insert(agent);
        }
    }
    for agent in to_remove {
        adapter_for(agent).upsert_or_remove_mcp(paths, mcp_id, None, retention)?;
        ledger.unrecord_mcp(agent, mcp_id);
        if let Some(entry) = config.mcp_servers.get_mut(mcp_id) {
            entry.agents.remove(&agent);
        }
    }

    ledger.save(paths)?;
    config.save(paths)?;
    Ok(warnings)
}

/// Removes a managed MCP server from all enabled Agents and deletes it from `preen.toml`.
pub fn delete_managed_mcp(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    server_id: &str,
) -> Result<()> {
    let server_id = validate_safe_mcp_key(server_id)?;
    let Some(entry) = config.mcp_servers.get(server_id).cloned() else {
        bail!("未找到已纳管的 MCP 服务 `{server_id}`");
    };
    let retention = config.settings.backup_retention;
    let mut target_agents = entry.agents.clone();
    for agent in AgentId::ALL {
        if ledger.owns_mcp(agent, server_id) {
            target_agents.insert(agent);
        }
    }
    for agent in target_agents {
        adapter_for(agent).upsert_or_remove_mcp(paths, server_id, None, retention)?;
        ledger.unrecord_mcp(agent, server_id);
    }
    config.mcp_servers.remove(server_id);
    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Pure read-only host inspection across all 17 Agents, detecting installation state, unmanaged
/// Skills & MCP servers, disabled MCP servers, parse errors, and skill/MCP drift.
pub fn inspect_host_agents(
    paths: &PreenPaths,
    config: &PreenConfig,
    ledger: &OwnershipLedger,
) -> HostScanReport {
    let skill_drift_report = detect_skill_drift(
        paths,
        &config.skills,
        &config.skill_sources,
        &ledger.skill_mounts,
        &ledger.managed_skills,
    );
    let mut skill_drift_by_agent: BTreeMap<AgentId, Vec<SkillDriftItem>> = BTreeMap::new();
    let mut universal_drifted_skills = 0usize;
    for item in skill_drift_report.drifted_items() {
        match item.target {
            SkillTarget::Agent(agent) => {
                skill_drift_by_agent
                    .entry(agent)
                    .or_default()
                    .push(SkillDriftItem {
                        skill_id: item.skill_id.clone(),
                        status: item.status,
                        detail: item.detail.clone(),
                    });
            }
            SkillTarget::Universal => {
                universal_drifted_skills += 1;
            }
        }
    }

    let store_canon =
        fs::canonicalize(paths.skills_store_dir()).unwrap_or_else(|_| paths.skills_store_dir());

    let mut summaries = Vec::with_capacity(AgentId::ALL.len());
    let mut total_unmanaged = 0usize;
    let mut total_drifted_skills = universal_drifted_skills;
    let mut total_drifted_mcps = 0usize;
    let mut total_parse_errors = 0usize;

    for agent in AgentId::ALL {
        let adapter = adapter_for(agent);
        let detection_status = adapter.detection_status(paths);
        let detected = detection_status.is_detected();
        let config_path = adapter.config_path(paths);
        let detected_hosts: Vec<PathBuf> = if detected {
            adapter
                .all_config_paths(paths)
                .into_iter()
                .filter(|p| p.exists())
                .collect()
        } else {
            Vec::new()
        };
        let skills_dir = adapter.skills_dir(paths);

        // Uninstalled / undetected clients must never contribute residual files or missing-mount
        // drift to host attention counts or Quick Sync previews.
        if !detected {
            let _ = skill_drift_by_agent.remove(&agent);
            summaries.push(AgentScanSummary {
                agent,
                display_name: agent.display_name(),
                detected: false,
                detection_status,
                config_path,
                detected_hosts,
                skills_dir,
                managed_skills: Vec::new(),
                unmanaged_skills: Vec::new(),
                managed_mcps: Vec::new(),
                unmanaged_mcps: Vec::new(),
                disabled_mcps: Vec::new(),
                drifted_skills: Vec::new(),
                drifted_mcps: Vec::new(),
                parse_error: None,
                has_backup: adapter.latest_backup(paths).is_some(),
            });
            continue;
        }

        // 1. Skills attribution with canonical symlink chain resolution
        let mut managed_skills = Vec::new();
        let mut unmanaged_skills = Vec::new();
        for disc in adapter.scan_skills_dir(paths) {
            if is_managed_workflow_skill_artifact(
                paths, config, ledger, agent, &disc.id, &disc.path,
            ) {
                continue;
            }
            let is_managed = is_discovered_skill_managed(
                paths,
                config,
                ledger,
                agent,
                &disc.id,
                &disc.path,
                &store_canon,
            );
            if is_managed {
                managed_skills.push(disc.id);
            } else {
                unmanaged_skills.push(disc.id);
            }
        }

        // 2. MCP servers + drift + explicit parse error reporting
        let mut managed_mcps = Vec::new();
        let mut unmanaged_mcps = Vec::new();
        let mut disabled_mcps = Vec::new();
        let mut drifted_mcps = Vec::new();
        let mut parse_error = None;

        match adapter.read_mcp_servers_detailed(paths) {
            Ok(found_mcps) => {
                // Classify present entries
                for (mcp_id, read_srv) in &found_mcps {
                    if read_srv.disabled {
                        disabled_mcps.push(mcp_id.clone());
                        continue;
                    }
                    let is_managed = config
                        .mcp_servers
                        .get(mcp_id)
                        .is_some_and(|m| m.agents.contains(&agent))
                        || ledger.owns_mcp(agent, mcp_id);
                    if is_managed {
                        managed_mcps.push(mcp_id.clone());
                    } else {
                        unmanaged_mcps.push(mcp_id.clone());
                    }
                }

                // Detect MCP drift against declared config
                for (mcp_id, declared) in &config.mcp_servers {
                    if !declared.agents.contains(&agent) {
                        continue;
                    }
                    if declared.transport == McpTransport::Sse && !agent.supports_sse() {
                        drifted_mcps.push(McpDriftItem {
                            server_id: mcp_id.clone(),
                            kind: McpDriftKind::UnsupportedTransport,
                            detail: format!("{} 不支持旧版 SSE 协议", agent.display_name()),
                        });
                        continue;
                    }
                    match found_mcps.get(mcp_id) {
                        None => drifted_mcps.push(McpDriftItem {
                            server_id: mcp_id.clone(),
                            kind: McpDriftKind::MissingInAgent,
                            detail: "preen.toml 已启用，但宿主配置文件中缺少该条目".to_string(),
                        }),
                        Some(actual) if actual.disabled => drifted_mcps.push(McpDriftItem {
                            server_id: mcp_id.clone(),
                            kind: McpDriftKind::DisabledExternally,
                            detail: "该 MCP 服务在宿主配置中被手动禁用".to_string(),
                        }),
                        Some(actual) if !actual.entry.matches_for_agent(declared, agent) => {
                            drifted_mcps.push(McpDriftItem {
                                server_id: mcp_id.clone(),
                                kind: McpDriftKind::ModifiedExternally,
                                detail: format!(
                                    "宿主配置与 Preen 定义不一致（宿主：{}）",
                                    actual.entry.endpoint_summary()
                                ),
                            });
                        }
                        Some(_) => {}
                    }
                }
            }
            Err(err) => {
                parse_error = Some(format!("{err:#}"));
                total_parse_errors += 1;
            }
        }

        let drifted_skills = skill_drift_by_agent.remove(&agent).unwrap_or_default();
        total_unmanaged += unmanaged_skills.len() + unmanaged_mcps.len();
        total_drifted_skills += drifted_skills.len();
        total_drifted_mcps += drifted_mcps.len();

        summaries.push(AgentScanSummary {
            agent,
            display_name: agent.display_name(),
            detected,
            detection_status,
            config_path,
            detected_hosts,
            skills_dir,
            managed_skills,
            unmanaged_skills,
            managed_mcps,
            unmanaged_mcps,
            disabled_mcps,
            drifted_skills,
            drifted_mcps,
            parse_error,
            has_backup: adapter.latest_backup(paths).is_some(),
        });
    }

    HostScanReport {
        agents: summaries,
        imported_skills: Vec::new(),
        imported_mcps: Vec::new(),
        skipped_conflicts: Vec::new(),
        total_unmanaged,
        total_drifted_skills,
        total_drifted_mcps,
        total_parse_errors,
    }
}

fn is_managed_workflow_skill_artifact(
    paths: &PreenPaths,
    config: &PreenConfig,
    ledger: &OwnershipLedger,
    agent: AgentId,
    skill_id: &str,
    disc_path: &Path,
) -> bool {
    if config.skills.contains_key(skill_id) {
        return false;
    }
    let disc_canon = fs::canonicalize(disc_path).ok();
    if let Some(wf_map) = ledger.managed_workflows.get(&agent) {
        for rec in wf_map.values() {
            if let Some(parent) = rec.artifact_path.parent() {
                if parent == disc_path {
                    return true;
                }
                if let (Some(dc), Ok(pc)) = (disc_canon.as_ref(), fs::canonicalize(parent))
                    && dc == &pc
                {
                    return true;
                }
            }
        }
    }
    if let Some(wf_id) = skill_id.strip_prefix("flow-")
        && (config.workflows.contains_key(wf_id)
            || paths
                .workflows_store_dir()
                .join(format!("{wf_id}.toml"))
                .is_file())
    {
        return true;
    }
    false
}

fn is_discovered_skill_managed(
    paths: &PreenPaths,
    config: &PreenConfig,
    ledger: &OwnershipLedger,
    agent: AgentId,
    skill_id: &str,
    disc_path: &Path,
    store_canon: &Path,
) -> bool {
    if config
        .skills
        .get(skill_id)
        .is_some_and(|s| s.agents.contains(&agent))
    {
        return true;
    }
    if ledger.owns_skill(agent, skill_id) {
        return true;
    }
    if let Ok(canon) = fs::canonicalize(disc_path) {
        let legacy_canon = fs::canonicalize(paths.legacy_skills_store_dir())
            .unwrap_or_else(|_| paths.legacy_skills_store_dir());
        if config.skills.contains_key(skill_id)
            && (canon.starts_with(store_canon) || canon.starts_with(&legacy_canon))
        {
            return true;
        }
        if let Some(entry) = config.skills.get(skill_id) {
            let expected = resolve_skill_entry_dir(paths, skill_id, entry, &config.skill_sources);
            if let Ok(exp_canon) = fs::canonicalize(&expected)
                && exp_canon == canon
            {
                return true;
            }
        }
    }
    false
}

/// Scans all supported local Agents for managed, external unmanaged, and drifted Skills & MCP
/// servers. When `import_filter` is `Some(None)`, safely imports non-conflicting unmanaged assets
/// from all detected Agents; when `Some(Some(agent))`, imports only from that specific Agent.
pub fn scan_host_agents(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    import_filter: Option<Option<AgentId>>,
) -> Result<HostScanReport> {
    let mut imported_skills = Vec::new();
    let mut imported_mcps = Vec::new();
    let mut skipped_conflicts = Vec::new();

    if let Some(agent_scope) = import_filter {
        let scope = match agent_scope {
            Some(only) => AgentScope::Selected(BTreeSet::from([only])),
            None => AgentScope::DetectedOnly,
        };
        let opts = AutoConfigureOptions {
            scope,
            import_unmanaged_mcps: true,
            import_unmanaged_skills: true,
            sync_to_detected_agents: false,
            repair_drift: false,
            include_disabled_mcps: false,
            conflict_strategy: ConflictStrategy::Skip,
            dry_run: false,
        };
        let exec = execute_auto_configure(paths, config, ledger, &opts)?;
        imported_skills = exec.imported_skills;
        imported_mcps = exec.imported_mcps;
        skipped_conflicts = exec.skipped_conflicts;
    }

    let mut report = inspect_host_agents(paths, config, ledger);
    report.imported_skills = imported_skills;
    report.imported_mcps = imported_mcps;
    report.skipped_conflicts = skipped_conflicts;
    Ok(report)
}

/// Computes a pure read-only dry-run `AutoConfigurePlan` describing every import, attach, mount,
/// MCP upsert, drift repair, conflict, and capability warning without modifying any files.
pub fn plan_auto_configure(
    paths: &PreenPaths,
    config: &PreenConfig,
    ledger: &OwnershipLedger,
    options: &AutoConfigureOptions,
) -> Result<AutoConfigurePlan> {
    let scan = inspect_host_agents(paths, config, ledger);
    let target_agents = resolve_target_agents(&scan, &options.scope);
    let mut plan = AutoConfigurePlan {
        dry_run: options.dry_run,
        ..Default::default()
    };

    // Track agents whose configs failed JSON/TOML parsing (never overwrite corrupt files)
    let mut broken_agents = BTreeSet::new();
    for s in &scan.agents {
        if target_agents.contains(&s.agent)
            && let Some(err) = &s.parse_error
        {
            broken_agents.insert(s.agent);
            plan.warnings.push(format!(
                "{} 配置文件解析失败（已跳过写入以保护原文件）：{err}",
                s.display_name
            ));
        }
    }

    // Build simulated views of skills (with hashes) & MCPs so multi-agent dedup/conflict planning
    // matches execution 1:1.
    let mut sim_skills: BTreeMap<String, (SkillEntry, Option<PathBuf>, Option<String>)> =
        BTreeMap::new();
    for (id, entry) in &config.skills {
        let dir = resolve_skill_entry_dir(paths, id, entry, &config.skill_sources);
        let canon = fs::canonicalize(&dir).ok();
        let hash = canon
            .as_deref()
            .and_then(|d| compute_skill_content_hash(d).ok());
        sim_skills.insert(id.clone(), (entry.clone(), canon, hash));
    }

    let mut sim_mcps: BTreeMap<String, McpServerEntry> = config.mcp_servers.clone();

    // Cache detailed host MCP reads once per target agent
    let mut host_mcps_by_agent: BTreeMap<AgentId, BTreeMap<String, ReadMcpServer>> =
        BTreeMap::new();
    for &agent in &target_agents {
        if broken_agents.contains(&agent) {
            continue;
        }
        if let Ok(map) = adapter_for(agent).read_mcp_servers_detailed(paths) {
            host_mcps_by_agent.insert(agent, map);
        }
    }

    // 1. Plan unmanaged Skill imports & conflict checks
    if options.import_unmanaged_skills {
        for &agent in &target_agents {
            if !agent.supports_skills() {
                continue;
            }
            for disc in adapter_for(agent).scan_skills_dir(paths) {
                if is_managed_workflow_skill_artifact(
                    paths, config, ledger, agent, &disc.id, &disc.path,
                ) {
                    continue;
                }
                if validate_safe_slug(&disc.id).is_err() {
                    plan.warnings.push(format!(
                        "跳过 {} 中的非法技能目录名：`{}`",
                        agent.display_name(),
                        disc.id
                    ));
                    continue;
                }
                let disc_canon = fs::canonicalize(&disc.path).ok();
                let disc_hash = compute_skill_content_hash(&disc.path).ok();

                if let Some((existing, exp_canon, exp_hash)) = sim_skills.get_mut(&disc.id) {
                    if existing.agents.contains(&agent) {
                        continue;
                    }
                    let same_canon = exp_canon.is_some() && exp_canon == &disc_canon;
                    let same_hash = exp_hash.is_some() && exp_hash == &disc_hash;
                    if same_canon || same_hash {
                        existing.agents.insert(agent);
                        plan.affected_agents.insert(agent);
                        plan.actions.push(PlannedAction {
                            kind: PlannedActionKind::AttachSkillAgent,
                            id: disc.id.clone(),
                            agent,
                            universal_target: false,
                            detail: format!("内容一致，关联至已纳管技能 `{}`", disc.id),
                        });
                    } else {
                        let conflict = AutoConfigConflict {
                            kind: AutoConfigAssetKind::Skill,
                            id: disc.id.clone(),
                            agent,
                            universal_target: false,
                            existing_summary: exp_canon
                                .as_ref()
                                .map(|p| paths.shorten_home(p))
                                .unwrap_or_else(|| "Preen 技能仓库".to_string()),
                            incoming_summary: paths.shorten_home(&disc.path),
                            reason: "同名技能在不同客户端下内容不一致".to_string(),
                        };
                        match options.conflict_strategy {
                            ConflictStrategy::Skip => plan.conflicts.push(conflict),
                            ConflictStrategy::RenameWithSuffix => {
                                let renamed = unique_renamed_slug(&disc.id, agent, &sim_skills);
                                let mut new_entry = SkillEntry {
                                    source: crate::core::model::SkillSource::Local {
                                        path: format!("skills/{renamed}"),
                                    },
                                    agents: BTreeSet::new(),
                                    universal: false,
                                    tags: Vec::new(),
                                    description: None,
                                };
                                new_entry.agents.insert(agent);
                                sim_skills
                                    .insert(renamed.clone(), (new_entry, disc_canon, disc_hash));
                                plan.affected_agents.insert(agent);
                                plan.actions.push(PlannedAction {
                                    kind: PlannedActionKind::ImportSkill,
                                    id: renamed.clone(),
                                    agent,
                                    universal_target: false,
                                    detail: format!("冲突改名导入：{} -> `{renamed}`", disc.id),
                                });
                            }
                            ConflictStrategy::PreferPreen => {
                                existing.agents.insert(agent);
                                plan.affected_agents.insert(agent);
                                plan.actions.push(PlannedAction {
                                    kind: PlannedActionKind::MountSkill,
                                    id: disc.id.clone(),
                                    agent,
                                    universal_target: false,
                                    detail: "冲突以 Preen 版本为准（先备份宿主目录再挂载）"
                                        .to_string(),
                                });
                            }
                            ConflictStrategy::PreferAgent => {
                                existing.agents.insert(agent);
                                *exp_canon = disc_canon;
                                *exp_hash = disc_hash;
                                plan.affected_agents.insert(agent);
                                plan.actions.push(PlannedAction {
                                    kind: PlannedActionKind::ImportSkill,
                                    id: disc.id.clone(),
                                    agent,
                                    universal_target: false,
                                    detail: format!(
                                        "冲突以 {} 版本覆盖更新 Preen 技能仓库",
                                        agent.display_name()
                                    ),
                                });
                            }
                        }
                    }
                } else {
                    let mut new_entry = SkillEntry {
                        source: crate::core::model::SkillSource::Local {
                            path: format!("skills/{}", disc.id),
                        },
                        agents: BTreeSet::from([agent]),
                        universal: false,
                        tags: Vec::new(),
                        description: None,
                    };
                    new_entry.agents.insert(agent);
                    sim_skills.insert(disc.id.clone(), (new_entry, disc_canon, disc_hash));
                    plan.affected_agents.insert(agent);
                    plan.actions.push(PlannedAction {
                        kind: PlannedActionKind::ImportSkill,
                        id: disc.id.clone(),
                        agent,
                        universal_target: false,
                        detail: if disc.is_symlink {
                            format!("原位纳管外部软链技能 `{}`", disc.id)
                        } else {
                            format!("备份并导入技能 `{}` 至统一仓库", disc.id)
                        },
                    });
                }
            }
        }
    }

    // 2. Plan unmanaged MCP imports & semantic-signature dedup/conflict checks
    if options.import_unmanaged_mcps {
        for (&agent, found_map) in &host_mcps_by_agent {
            for (mcp_id, read_srv) in found_map {
                if read_srv.disabled && !options.include_disabled_mcps {
                    continue;
                }
                if validate_safe_mcp_key(mcp_id).is_err() {
                    plan.warnings.push(format!(
                        "跳过 {} 中的非法 MCP 名称：`{mcp_id}`",
                        agent.display_name()
                    ));
                    continue;
                }

                if let Some(existing) = sim_mcps.get_mut(mcp_id) {
                    if existing.agents.contains(&agent) {
                        continue;
                    }
                    if existing.matches_for_agent(&read_srv.entry, agent) {
                        if !read_srv.disabled {
                            existing.agents.insert(agent);
                            plan.affected_agents.insert(agent);
                            plan.actions.push(PlannedAction {
                                kind: PlannedActionKind::AttachMcpAgent,
                                id: mcp_id.clone(),
                                agent,
                                universal_target: false,
                                detail: format!("配置语义一致，关联至已纳管 MCP `{mcp_id}`"),
                            });
                        }
                    } else {
                        let conflict = AutoConfigConflict {
                            kind: AutoConfigAssetKind::Mcp,
                            id: mcp_id.clone(),
                            agent,
                            universal_target: false,
                            existing_summary: existing.endpoint_summary(),
                            incoming_summary: read_srv.entry.endpoint_summary(),
                            reason: "同名 MCP 服务在不同客户端下参数不一致".to_string(),
                        };
                        match options.conflict_strategy {
                            ConflictStrategy::Skip => plan.conflicts.push(conflict),
                            ConflictStrategy::RenameWithSuffix => {
                                let renamed = unique_renamed_mcp_key(mcp_id, agent, &sim_mcps);
                                let mut entry = read_srv.entry.clone();
                                if !read_srv.disabled {
                                    entry.agents.insert(agent);
                                }
                                sim_mcps.insert(renamed.clone(), entry);
                                plan.affected_agents.insert(agent);
                                plan.actions.push(PlannedAction {
                                    kind: PlannedActionKind::ImportMcp,
                                    id: renamed.clone(),
                                    agent,
                                    universal_target: false,
                                    detail: format!("冲突改名导入：{mcp_id} -> `{renamed}`"),
                                });
                            }
                            ConflictStrategy::PreferPreen => {
                                existing.agents.insert(agent);
                                plan.affected_agents.insert(agent);
                                plan.actions.push(PlannedAction {
                                    kind: PlannedActionKind::UpsertMcp,
                                    id: mcp_id.clone(),
                                    agent,
                                    universal_target: false,
                                    detail: "冲突以 Preen 定义覆写宿主 MCP 配置".to_string(),
                                });
                            }
                            ConflictStrategy::PreferAgent => {
                                let mut merged_agents = existing.agents.clone();
                                if !read_srv.disabled {
                                    merged_agents.insert(agent);
                                }
                                let mut replacement = read_srv.entry.clone();
                                replacement.agents = merged_agents;
                                replacement.description = existing.description.clone();
                                *existing = replacement;
                                plan.affected_agents.insert(agent);
                                plan.actions.push(PlannedAction {
                                    kind: PlannedActionKind::ImportMcp,
                                    id: mcp_id.clone(),
                                    agent,
                                    universal_target: false,
                                    detail: format!(
                                        "冲突以 {} 定义更新 Preen MCP 配置",
                                        agent.display_name()
                                    ),
                                });
                            }
                        }
                    }
                } else {
                    let mut entry = read_srv.entry.clone();
                    if !read_srv.disabled {
                        entry.agents.insert(agent);
                    }
                    sim_mcps.insert(mcp_id.clone(), entry);
                    plan.affected_agents.insert(agent);
                    plan.actions.push(PlannedAction {
                        kind: PlannedActionKind::ImportMcp,
                        id: mcp_id.clone(),
                        agent,
                        universal_target: false,
                        detail: if read_srv.disabled {
                            format!("登记已禁用 MCP `{mcp_id}`（保持未启用）")
                        } else {
                            format!(
                                "导入 MCP `{mcp_id}`（{}）",
                                read_srv.entry.endpoint_summary()
                            )
                        },
                    });
                }
            }
        }
    }

    // 3. Plan drift repairs on existing managed bindings
    if options.repair_drift {
        let include_universal = matches!(options.scope, AgentScope::DetectedOnly | AgentScope::All);
        let fallback_universal_agent = target_agents
            .iter()
            .next()
            .copied()
            .unwrap_or(AgentId::Codex);
        let skill_drift = detect_skill_drift(
            paths,
            &config.skills,
            &config.skill_sources,
            &ledger.skill_mounts,
            &ledger.managed_skills,
        );
        for item in skill_drift.drifted_items() {
            let in_scope = match item.target {
                SkillTarget::Universal => include_universal,
                SkillTarget::Agent(a) => target_agents.contains(&a),
            };
            if !in_scope {
                continue;
            }
            let is_universal = matches!(item.target, SkillTarget::Universal);
            let agent_for_action = match item.target {
                SkillTarget::Agent(a) => a,
                SkillTarget::Universal => fallback_universal_agent,
            };
            let owned = is_owned_in_ledger(
                &ledger.skill_mounts,
                &ledger.managed_skills,
                item.target,
                &item.skill_id,
            );
            if matches!(
                item.status,
                MountDriftStatus::Missing
                    | MountDriftStatus::BrokenSymlink
                    | MountDriftStatus::StaleCopy
                    | MountDriftStatus::OrphanMount
            ) || (item.status == MountDriftStatus::Retargeted && owned)
            {
                if let SkillTarget::Agent(a) = item.target {
                    plan.affected_agents.insert(a);
                }
                plan.actions.push(PlannedAction {
                    kind: PlannedActionKind::RepairSkillMount,
                    id: item.skill_id.clone(),
                    agent: agent_for_action,
                    universal_target: is_universal,
                    detail: format!("修复技能漂移（{:?}）：{}", item.status, item.detail),
                });
            } else if item.status == MountDriftStatus::UnmanagedCollision
                && is_identical_skill_dir_collision(
                    paths,
                    &config.skills,
                    &config.skill_sources,
                    &item.skill_id,
                    &item.target_path,
                )
                .is_some()
            {
                if let SkillTarget::Agent(a) = item.target {
                    plan.affected_agents.insert(a);
                }
                plan.actions.push(PlannedAction {
                    kind: PlannedActionKind::RepairSkillMount,
                    id: item.skill_id.clone(),
                    agent: agent_for_action,
                    universal_target: is_universal,
                    detail: format!("内容一致，接管并统一为 Preen 托管挂载：`{}`", item.skill_id),
                });
            } else if matches!(
                item.status,
                MountDriftStatus::UnmanagedCollision | MountDriftStatus::Retargeted
            ) {
                let existing_summary = item
                    .expected_source
                    .as_ref()
                    .map(|p| paths.shorten_home(p))
                    .unwrap_or_else(|| "Preen 技能仓库".to_string());
                let incoming_summary = paths.shorten_home(&item.target_path);
                let host_is_dir = fs::symlink_metadata(&item.target_path)
                    .ok()
                    .is_some_and(|m| !crate::platform::is_link_or_junction(&m) && m.is_dir());

                match options.conflict_strategy {
                    ConflictStrategy::PreferPreen => {
                        if let SkillTarget::Agent(a) = item.target {
                            plan.affected_agents.insert(a);
                        }
                        plan.actions.push(PlannedAction {
                            kind: PlannedActionKind::RepairSkillMount,
                            id: item.skill_id.clone(),
                            agent: agent_for_action,
                            universal_target: is_universal,
                            detail: "冲突以 Preen 版本为准（先备份宿主目录再挂载）".to_string(),
                        });
                    }
                    ConflictStrategy::PreferAgent if host_is_dir => {
                        if let SkillTarget::Agent(a) = item.target {
                            plan.affected_agents.insert(a);
                        }
                        let source_label = if is_universal {
                            "通用目录"
                        } else {
                            agent_for_action.display_name()
                        };
                        plan.actions.push(PlannedAction {
                            kind: PlannedActionKind::ImportSkill,
                            id: item.skill_id.clone(),
                            agent: agent_for_action,
                            universal_target: is_universal,
                            detail: format!("冲突以 {source_label} 版本覆盖更新 Preen 技能仓库"),
                        });
                    }
                    ConflictStrategy::RenameWithSuffix if host_is_dir => {
                        let renamed =
                            unique_renamed_slug(&item.skill_id, agent_for_action, &sim_skills);
                        let mut new_entry = SkillEntry {
                            source: crate::core::model::SkillSource::Local {
                                path: format!("skills/{renamed}"),
                            },
                            agents: if is_universal {
                                BTreeSet::new()
                            } else {
                                BTreeSet::from([agent_for_action])
                            },
                            universal: is_universal,
                            tags: Vec::new(),
                            description: None,
                        };
                        if !is_universal {
                            new_entry.agents.insert(agent_for_action);
                        }
                        let disc_canon = fs::canonicalize(&item.target_path).ok();
                        let disc_hash = compute_skill_content_hash(&item.target_path).ok();
                        sim_skills.insert(renamed.clone(), (new_entry, disc_canon, disc_hash));
                        if let SkillTarget::Agent(a) = item.target {
                            plan.affected_agents.insert(a);
                        }
                        plan.actions.push(PlannedAction {
                            kind: PlannedActionKind::ImportSkill,
                            id: renamed.clone(),
                            agent: agent_for_action,
                            universal_target: is_universal,
                            detail: format!("冲突改名导入：{} -> `{renamed}`", item.skill_id),
                        });
                    }
                    _ => {
                        plan.conflicts.push(AutoConfigConflict {
                            kind: AutoConfigAssetKind::Skill,
                            id: item.skill_id.clone(),
                            agent: agent_for_action,
                            universal_target: is_universal,
                            existing_summary,
                            incoming_summary,
                            reason: "宿主目录存在不同内容的未托管技能，默认跳过不覆盖".to_string(),
                        });
                    }
                }
            }
        }

        for s in &scan.agents {
            if !target_agents.contains(&s.agent) || broken_agents.contains(&s.agent) {
                continue;
            }
            for drift in &s.drifted_mcps {
                match drift.kind {
                    McpDriftKind::MissingInAgent => {
                        plan.affected_agents.insert(s.agent);
                        plan.actions.push(PlannedAction {
                            kind: PlannedActionKind::RepairMcp,
                            id: drift.server_id.clone(),
                            agent: s.agent,
                            universal_target: false,
                            detail: "补写缺失的托管 MCP 配置".to_string(),
                        });
                    }
                    McpDriftKind::ModifiedExternally => {
                        if options.conflict_strategy == ConflictStrategy::PreferPreen {
                            plan.affected_agents.insert(s.agent);
                            plan.actions.push(PlannedAction {
                                kind: PlannedActionKind::RepairMcp,
                                id: drift.server_id.clone(),
                                agent: s.agent,
                                universal_target: false,
                                detail: "按 Preen 定义恢复被外部改动的 MCP 条目".to_string(),
                            });
                        } else if let Some(declared) = config.mcp_servers.get(&drift.server_id) {
                            let incoming = host_mcps_by_agent
                                .get(&s.agent)
                                .and_then(|m| m.get(&drift.server_id))
                                .map(|r| r.entry.endpoint_summary())
                                .unwrap_or_else(|| drift.detail.clone());
                            plan.conflicts.push(AutoConfigConflict {
                                kind: AutoConfigAssetKind::Mcp,
                                id: drift.server_id.clone(),
                                agent: s.agent,
                                universal_target: false,
                                existing_summary: declared.endpoint_summary(),
                                incoming_summary: incoming,
                                reason: "宿主 MCP 配置已被手动修改，默认不覆盖".to_string(),
                            });
                        }
                    }
                    McpDriftKind::DisabledExternally => {
                        plan.warnings.push(format!(
                            "{} 中的 MCP `{}` 在宿主侧被禁用，已保持原状",
                            s.display_name, drift.server_id
                        ));
                    }
                    McpDriftKind::UnsupportedTransport => {
                        plan.warnings.push(format!(
                            "{} 不支持 MCP `{}` 的传输协议，已跳过",
                            s.display_name, drift.server_id
                        ));
                    }
                }
            }
        }
    }

    // 4. Plan fan-out distribution to all target capable agents (`Distribute` mode)
    if options.sync_to_detected_agents {
        for (skill_id, (entry, _, _)) in &sim_skills {
            for &agent in &target_agents {
                if !agent.supports_skills() || entry.agents.contains(&agent) {
                    continue;
                }
                if entry.universal && agent.supports_universal_skills() {
                    continue;
                }
                if let Some(dir) = adapter_for(agent).skills_dir(paths)
                    && fs::symlink_metadata(dir.join(skill_id)).is_ok()
                    && !ledger.owns_skill(agent, skill_id)
                {
                    // Existing unmanaged dir collision already checked in Step 1 (if import enabled)
                    continue;
                }
                plan.affected_agents.insert(agent);
                plan.actions.push(PlannedAction {
                    kind: PlannedActionKind::MountSkill,
                    id: skill_id.clone(),
                    agent,
                    universal_target: false,
                    detail: format!("分发挂载技能 `{skill_id}` 至 {}", agent.display_name()),
                });
            }
        }

        for (mcp_id, entry) in &sim_mcps {
            for &agent in &target_agents {
                if broken_agents.contains(&agent)
                    || !agent.supports_mcp()
                    || entry.agents.contains(&agent)
                {
                    continue;
                }
                if entry.transport == McpTransport::Sse && !agent.supports_sse() {
                    plan.warnings.push(format!(
                        "{} 不支持旧版 SSE 协议，分发时已跳过 MCP `{mcp_id}`",
                        agent.display_name()
                    ));
                    continue;
                }
                if let Some(host_srv) = host_mcps_by_agent.get(&agent).and_then(|m| m.get(mcp_id))
                    && !host_srv.entry.matches_for_agent(entry, agent)
                    && options.conflict_strategy != ConflictStrategy::PreferPreen
                {
                    continue;
                }
                plan.affected_agents.insert(agent);
                plan.actions.push(PlannedAction {
                    kind: PlannedActionKind::UpsertMcp,
                    id: mcp_id.clone(),
                    agent,
                    universal_target: false,
                    detail: format!("分发同步 MCP `{mcp_id}` 至 {}", agent.display_name()),
                });
            }
        }
    }

    Ok(plan)
}

/// Executes Auto-Configuration / Sync according to `options`. When `options.dry_run` is `true`,
/// performs zero disk writes and returns the computed preview plan inside `AutoConfigureReport`.
pub fn execute_auto_configure(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    options: &AutoConfigureOptions,
) -> Result<AutoConfigureReport> {
    let plan = plan_auto_configure(paths, config, ledger, options)?;
    if options.dry_run {
        return Ok(AutoConfigureReport {
            dry_run: true,
            skipped_conflicts: plan.conflicts.clone(),
            warnings: plan.warnings.clone(),
            plan,
            ..Default::default()
        });
    }

    let scan = inspect_host_agents(paths, config, ledger);
    let target_agents = resolve_target_agents(&scan, &options.scope);
    let broken_agents: BTreeSet<AgentId> = scan
        .agents
        .iter()
        .filter(|s| target_agents.contains(&s.agent) && s.parse_error.is_some())
        .map(|s| s.agent)
        .collect();

    let mut report = AutoConfigureReport {
        dry_run: false,
        warnings: plan.warnings.clone(),
        plan: plan.clone(),
        ..Default::default()
    };

    let policy = config.settings.mount_policy;
    let retention = config.settings.backup_retention;
    let mut dirty = false;

    // Seamlessly promote any legacy `data_dir/skills/<id>` entries into standard `~/.agents/skills/<id>`
    // whenever `repair_drift` is active so Step 3 immediately updates active agent symlinks in one pass.
    if options.repair_drift
        && let Ok(migrated_ids) = migrate_legacy_store_skills(paths, &config.skills)
        && !migrated_ids.is_empty()
    {
        for mid in migrated_ids {
            ledger.remove_skill_mount(SkillTarget::Universal, &mid);
        }
        dirty = true;
    }

    // Track pre-existing latest backups per agent so we can collect newly created backups accurately
    let prev_backups: BTreeMap<AgentId, Option<PathBuf>> = target_agents
        .iter()
        .map(|&a| (a, adapter_for(a).latest_backup(paths).map(|b| b.path)))
        .collect();

    // 1. Import unmanaged Skills non-destructively
    if options.import_unmanaged_skills {
        for &agent in &target_agents {
            if !agent.supports_skills() {
                continue;
            }
            for disc in adapter_for(agent).scan_skills_dir(paths) {
                if is_managed_workflow_skill_artifact(
                    paths, config, ledger, agent, &disc.id, &disc.path,
                ) {
                    continue;
                }
                if validate_safe_slug(&disc.id).is_err() {
                    continue;
                }
                if is_managed_workflow_skill_artifact(
                    paths, config, ledger, agent, &disc.id, &disc.path,
                ) {
                    continue;
                }
                if config
                    .skills
                    .get(&disc.id)
                    .is_some_and(|s| s.agents.contains(&agent))
                {
                    continue;
                }

                if let Some(existing_entry) = config.skills.get(&disc.id).cloned() {
                    let existing_dir = resolve_skill_entry_dir(
                        paths,
                        &disc.id,
                        &existing_entry,
                        &config.skill_sources,
                    );
                    let exp_canon = fs::canonicalize(&existing_dir).ok();
                    let disc_canon = fs::canonicalize(&disc.path).ok();
                    let exp_hash = exp_canon
                        .as_deref()
                        .and_then(|d| compute_skill_content_hash(d).ok());
                    let disc_hash = compute_skill_content_hash(&disc.path).ok();

                    let same_canon = exp_canon.is_some() && exp_canon == disc_canon;
                    let same_hash = exp_hash.is_some() && exp_hash == disc_hash;

                    if same_canon || same_hash {
                        if let Some(entry) = config.skills.get_mut(&disc.id) {
                            entry.agents.insert(agent);
                        }
                        if let Some(hash) = disc_hash.or(exp_hash) {
                            let mount_kind = if disc.is_symlink {
                                AppliedMountKind::Symlink
                            } else {
                                AppliedMountKind::Copy
                            };
                            ledger.record_skill_mount(
                                SkillTarget::Agent(agent),
                                &disc.id,
                                ManagedMountRecord {
                                    mount_kind,
                                    source_dir: exp_canon.unwrap_or(existing_dir),
                                    content_hash: hash,
                                    updated_at: Utc::now(),
                                },
                            );
                        } else {
                            ledger.record_skill(agent, &disc.id);
                        }
                        dirty = true;
                    } else {
                        let conflict = AutoConfigConflict {
                            kind: AutoConfigAssetKind::Skill,
                            id: disc.id.clone(),
                            agent,
                            universal_target: false,
                            existing_summary: paths.shorten_home(&existing_dir),
                            incoming_summary: paths.shorten_home(&disc.path),
                            reason: "同名技能在不同客户端下内容不一致".to_string(),
                        };
                        match options.conflict_strategy {
                            ConflictStrategy::Skip => report.skipped_conflicts.push(conflict),
                            ConflictStrategy::RenameWithSuffix => {
                                let renamed =
                                    unique_renamed_skill_key(&disc.id, agent, &config.skills);
                                if let Ok((new_id, mut new_entry)) = import_local_skill_dir(
                                    paths,
                                    &disc.path,
                                    Some(&renamed),
                                    Vec::new(),
                                ) {
                                    if let Ok(bak) = backup_skill_dir(
                                        paths,
                                        agent.as_str(),
                                        &disc.id,
                                        &disc.path,
                                    ) {
                                        report.backups_created.push(bak);
                                    }
                                    let new_src = resolve_skill_entry_dir(
                                        paths,
                                        &new_id,
                                        &new_entry,
                                        &config.skill_sources,
                                    );
                                    let new_canon =
                                        fs::canonicalize(&new_src).unwrap_or(new_src.clone());
                                    if let Some(skills_root) = adapter_for(agent).skills_dir(paths)
                                    {
                                        let renamed_target = skills_root.join(&new_id);
                                        if let Ok(mk) = mount_skill_directory(
                                            &new_canon,
                                            &renamed_target,
                                            &new_id,
                                            policy,
                                            true,
                                        ) {
                                            let hash = compute_skill_content_hash(&new_canon)
                                                .unwrap_or_default();
                                            ledger.record_skill_mount(
                                                SkillTarget::Agent(agent),
                                                &new_id,
                                                ManagedMountRecord {
                                                    mount_kind: mk,
                                                    source_dir: new_canon,
                                                    content_hash: hash,
                                                    updated_at: Utc::now(),
                                                },
                                            );
                                            let _ =
                                                crate::platform::remove_entry_no_follow(&disc.path);
                                        }
                                    }
                                    new_entry.agents.insert(agent);
                                    config.skills.insert(new_id.clone(), new_entry);
                                    report.imported_skills.push(new_id);
                                    dirty = true;
                                }
                            }
                            ConflictStrategy::PreferPreen => {
                                if let Ok(bak) =
                                    backup_skill_dir(paths, agent.as_str(), &disc.id, &disc.path)
                                {
                                    report.backups_created.push(bak);
                                }
                                let canon_src =
                                    fs::canonicalize(&existing_dir).unwrap_or(existing_dir.clone());
                                if let Ok(kind) = mount_skill_directory(
                                    &canon_src, &disc.path, &disc.id, policy, true,
                                ) {
                                    let hash =
                                        compute_skill_content_hash(&canon_src).unwrap_or_default();
                                    ledger.record_skill_mount(
                                        SkillTarget::Agent(agent),
                                        &disc.id,
                                        ManagedMountRecord {
                                            mount_kind: kind,
                                            source_dir: canon_src,
                                            content_hash: hash,
                                            updated_at: Utc::now(),
                                        },
                                    );
                                    if let Some(entry) = config.skills.get_mut(&disc.id) {
                                        entry.agents.insert(agent);
                                    }
                                    report.synced_skills += 1;
                                    dirty = true;
                                }
                            }
                            ConflictStrategy::PreferAgent => {
                                if existing_dir.exists()
                                    && let Ok(bak) =
                                        backup_skill_dir(paths, "store", &disc.id, &existing_dir)
                                {
                                    report.backups_created.push(bak);
                                }
                                if let Ok((imported_id, mut new_entry)) = import_local_skill_dir(
                                    paths,
                                    &disc.path,
                                    Some(&disc.id),
                                    existing_entry.tags.clone(),
                                ) {
                                    new_entry.agents = existing_entry.agents.clone();
                                    new_entry.agents.insert(agent);
                                    new_entry.universal = existing_entry.universal;
                                    config.skills.insert(imported_id.clone(), new_entry);
                                    let _ = refresh_copied_mounts_for_skill(
                                        paths,
                                        &config.skills,
                                        &config.skill_sources,
                                        &mut ledger.skill_mounts,
                                        &mut ledger.managed_skills,
                                        policy,
                                        &imported_id,
                                    );
                                    report.imported_skills.push(imported_id);
                                    dirty = true;
                                }
                            }
                        }
                    }
                } else {
                    let mode = if disc.is_symlink {
                        AdoptMode::LinkInPlace
                    } else {
                        AdoptMode::CopyToStore
                    };
                    match adopt_external_skill(
                        paths,
                        &mut config.skills,
                        &config.skill_sources,
                        &mut ledger.skill_mounts,
                        &mut ledger.managed_skills,
                        policy,
                        &disc.path,
                        Some(&disc.id),
                        mode,
                        Some(SkillTarget::Agent(agent)),
                    ) {
                        Ok(adopted) => {
                            if let Some(bak) = adopted.backup_path {
                                report.backups_created.push(bak);
                            }
                            report.imported_skills.push(adopted.skill_id);
                            dirty = true;
                        }
                        Err(err) => {
                            report.warnings.push(format!(
                                "导入 {} 的技能 `{}` 失败：{err:#}",
                                agent.display_name(),
                                disc.id
                            ));
                        }
                    }
                }
            }
        }
    }

    // 2. Import unmanaged MCP servers with semantic dedup & conflict protection
    if options.import_unmanaged_mcps {
        for &agent in &target_agents {
            if broken_agents.contains(&agent) {
                continue;
            }
            let Ok(found_mcps) = adapter_for(agent).read_mcp_servers_detailed(paths) else {
                continue;
            };
            for (mcp_id, read_srv) in found_mcps {
                if read_srv.disabled && !options.include_disabled_mcps {
                    continue;
                }
                if validate_safe_mcp_key(&mcp_id).is_err() {
                    continue;
                }
                if config
                    .mcp_servers
                    .get(&mcp_id)
                    .is_some_and(|m| m.agents.contains(&agent))
                {
                    continue;
                }

                if let Some(existing) = config.mcp_servers.get_mut(&mcp_id) {
                    if existing.matches_for_agent(&read_srv.entry, agent) {
                        if !read_srv.disabled && existing.agents.insert(agent) {
                            ledger.record_mcp(agent, &mcp_id);
                            dirty = true;
                        }
                    } else {
                        let conflict = AutoConfigConflict {
                            kind: AutoConfigAssetKind::Mcp,
                            id: mcp_id.clone(),
                            agent,
                            universal_target: false,
                            existing_summary: existing.endpoint_summary(),
                            incoming_summary: read_srv.entry.endpoint_summary(),
                            reason: "同名 MCP 服务在不同客户端下参数不一致".to_string(),
                        };
                        match options.conflict_strategy {
                            ConflictStrategy::Skip => report.skipped_conflicts.push(conflict),
                            ConflictStrategy::RenameWithSuffix => {
                                let renamed =
                                    unique_renamed_mcp_key(&mcp_id, agent, &config.mcp_servers);
                                let mut entry = read_srv.entry;
                                if !read_srv.disabled {
                                    adapter_for(agent).upsert_or_remove_mcp(
                                        paths,
                                        &renamed,
                                        Some(&entry),
                                        retention,
                                    )?;
                                    adapter_for(agent)
                                        .upsert_or_remove_mcp(paths, &mcp_id, None, retention)?;
                                    entry.agents.insert(agent);
                                    ledger.record_mcp(agent, &renamed);
                                }
                                config.mcp_servers.insert(renamed.clone(), entry);
                                report.imported_mcps.push(renamed);
                                dirty = true;
                            }
                            ConflictStrategy::PreferPreen => {
                                let spec = existing.clone();
                                if !(spec.transport == McpTransport::Sse && !agent.supports_sse()) {
                                    adapter_for(agent).upsert_or_remove_mcp(
                                        paths,
                                        &mcp_id,
                                        Some(&spec),
                                        retention,
                                    )?;
                                    existing.agents.insert(agent);
                                    ledger.record_mcp(agent, &mcp_id);
                                    report.synced_mcps += 1;
                                    dirty = true;
                                }
                            }
                            ConflictStrategy::PreferAgent => {
                                let mut merged_agents = existing.agents.clone();
                                if !read_srv.disabled {
                                    merged_agents.insert(agent);
                                    ledger.record_mcp(agent, &mcp_id);
                                }
                                let mut replacement = read_srv.entry;
                                replacement.agents = merged_agents.clone();
                                replacement.description = existing.description.clone();
                                for &peer in &merged_agents {
                                    if peer != agent
                                        && !broken_agents.contains(&peer)
                                        && !(replacement.transport == McpTransport::Sse
                                            && !peer.supports_sse())
                                    {
                                        adapter_for(peer).upsert_or_remove_mcp(
                                            paths,
                                            &mcp_id,
                                            Some(&replacement),
                                            retention,
                                        )?;
                                        ledger.record_mcp(peer, &mcp_id);
                                        report.synced_mcps += 1;
                                    }
                                }
                                *existing = replacement;
                                report.imported_mcps.push(mcp_id);
                                dirty = true;
                            }
                        }
                    }
                } else {
                    let mut entry = read_srv.entry;
                    if !read_srv.disabled {
                        entry.agents.insert(agent);
                        ledger.record_mcp(agent, &mcp_id);
                    }
                    config.mcp_servers.insert(mcp_id.clone(), entry);
                    report.imported_mcps.push(mcp_id);
                    dirty = true;
                }
            }
        }
    }

    // 3. Repair drift on existing managed bindings (strictly scoped to `target_agents`!)
    if options.repair_drift {
        let include_universal = matches!(options.scope, AgentScope::DetectedOnly | AgentScope::All);
        let mut allowed_skill_targets = BTreeSet::new();
        if include_universal {
            allowed_skill_targets.insert(SkillTarget::Universal);
        }
        for &agent in &target_agents {
            allowed_skill_targets.insert(SkillTarget::Agent(agent));
        }

        let fallback_universal_agent = target_agents
            .iter()
            .next()
            .copied()
            .unwrap_or(AgentId::Codex);

        let skill_reconcile = reconcile_skill_drift_scoped(
            paths,
            &config.skills,
            &config.skill_sources,
            &mut ledger.skill_mounts,
            &mut ledger.managed_skills,
            policy,
            None,
            Some(&allowed_skill_targets),
            false,
        )?;
        if skill_reconcile.applied_count > 0 {
            report.repaired_items += skill_reconcile.applied_count;
            dirty = true;
        }
        for act in skill_reconcile.actions {
            if let Some(err) = act.error {
                report.warnings.push(format!(
                    "修复技能 `{}` ({:?}) 失败：{err}",
                    act.skill_id, act.target
                ));
                continue;
            }
            if act.action == "skip_collision" {
                let in_scope = match act.target {
                    SkillTarget::Universal => include_universal,
                    SkillTarget::Agent(a) => target_agents.contains(&a),
                };
                if !in_scope {
                    continue;
                }
                let Some(existing_entry) = config.skills.get(&act.skill_id).cloned() else {
                    continue;
                };
                let existing_dir = resolve_skill_entry_dir(
                    paths,
                    &act.skill_id,
                    &existing_entry,
                    &config.skill_sources,
                );
                let is_universal = matches!(act.target, SkillTarget::Universal);
                let agent_for_action = match act.target {
                    SkillTarget::Agent(a) => a,
                    SkillTarget::Universal => fallback_universal_agent,
                };
                let scope_label = match act.target {
                    SkillTarget::Agent(a) => a.as_str(),
                    SkillTarget::Universal => "universal",
                };
                let host_is_dir = fs::symlink_metadata(&act.target_path)
                    .ok()
                    .is_some_and(|m| !crate::platform::is_link_or_junction(&m) && m.is_dir());

                match options.conflict_strategy {
                    ConflictStrategy::PreferPreen => {
                        if host_is_dir
                            && let Ok(bak) = backup_skill_dir(
                                paths,
                                scope_label,
                                &act.skill_id,
                                &act.target_path,
                            )
                        {
                            report.backups_created.push(bak);
                        }
                        let canon_src =
                            fs::canonicalize(&existing_dir).unwrap_or(existing_dir.clone());
                        if let Ok(kind) = mount_skill_directory(
                            &canon_src,
                            &act.target_path,
                            &act.skill_id,
                            policy,
                            true,
                        ) {
                            let hash = compute_skill_content_hash(&canon_src).unwrap_or_default();
                            ledger.record_skill_mount(
                                act.target,
                                &act.skill_id,
                                ManagedMountRecord {
                                    mount_kind: kind,
                                    source_dir: canon_src,
                                    content_hash: hash,
                                    updated_at: Utc::now(),
                                },
                            );
                            report.repaired_items += 1;
                            dirty = true;
                        }
                    }
                    ConflictStrategy::PreferAgent if host_is_dir => {
                        if existing_dir.exists()
                            && let Ok(bak) =
                                backup_skill_dir(paths, "store", &act.skill_id, &existing_dir)
                        {
                            report.backups_created.push(bak);
                        }
                        if let Ok((imported_id, mut new_entry)) = import_local_skill_dir(
                            paths,
                            &act.target_path,
                            Some(&act.skill_id),
                            existing_entry.tags.clone(),
                        ) {
                            new_entry.agents = existing_entry.agents.clone();
                            new_entry.universal = existing_entry.universal;
                            config.skills.insert(imported_id.clone(), new_entry);
                            let _ = refresh_copied_mounts_for_skill(
                                paths,
                                &config.skills,
                                &config.skill_sources,
                                &mut ledger.skill_mounts,
                                &mut ledger.managed_skills,
                                policy,
                                &imported_id,
                            );
                            let updated_dir = resolve_skill_entry_dir(
                                paths,
                                &imported_id,
                                &config.skills[&imported_id],
                                &config.skill_sources,
                            );
                            let canon_src =
                                fs::canonicalize(&updated_dir).unwrap_or(updated_dir.clone());
                            if let Ok(kind) = mount_skill_directory(
                                &canon_src,
                                &act.target_path,
                                &imported_id,
                                policy,
                                true,
                            ) {
                                let hash =
                                    compute_skill_content_hash(&canon_src).unwrap_or_default();
                                ledger.record_skill_mount(
                                    act.target,
                                    &imported_id,
                                    ManagedMountRecord {
                                        mount_kind: kind,
                                        source_dir: canon_src,
                                        content_hash: hash,
                                        updated_at: Utc::now(),
                                    },
                                );
                            }
                            report.imported_skills.push(imported_id);
                            report.repaired_items += 1;
                            dirty = true;
                        }
                    }
                    ConflictStrategy::RenameWithSuffix if host_is_dir => {
                        let renamed = unique_renamed_skill_key(
                            &act.skill_id,
                            agent_for_action,
                            &config.skills,
                        );
                        if let Ok((new_id, mut new_entry)) = import_local_skill_dir(
                            paths,
                            &act.target_path,
                            Some(&renamed),
                            Vec::new(),
                        ) {
                            new_entry.agents.insert(agent_for_action);
                            config.skills.insert(new_id.clone(), new_entry);
                            if let Ok(bak) = backup_skill_dir(
                                paths,
                                scope_label,
                                &act.skill_id,
                                &act.target_path,
                            ) {
                                report.backups_created.push(bak);
                            }
                            let canon_src =
                                fs::canonicalize(&existing_dir).unwrap_or(existing_dir.clone());
                            if let Ok(kind) = mount_skill_directory(
                                &canon_src,
                                &act.target_path,
                                &act.skill_id,
                                policy,
                                true,
                            ) {
                                let hash =
                                    compute_skill_content_hash(&canon_src).unwrap_or_default();
                                ledger.record_skill_mount(
                                    act.target,
                                    &act.skill_id,
                                    ManagedMountRecord {
                                        mount_kind: kind,
                                        source_dir: canon_src,
                                        content_hash: hash,
                                        updated_at: Utc::now(),
                                    },
                                );
                            }
                            report.imported_skills.push(new_id);
                            report.repaired_items += 1;
                            dirty = true;
                        }
                    }
                    _ => {
                        report.skipped_conflicts.push(AutoConfigConflict {
                            kind: AutoConfigAssetKind::Skill,
                            id: act.skill_id,
                            agent: agent_for_action,
                            universal_target: is_universal,
                            existing_summary: paths.shorten_home(&existing_dir),
                            incoming_summary: paths.shorten_home(&act.target_path),
                            reason: "宿主目录存在不同内容的未托管技能，默认跳过不覆盖".to_string(),
                        });
                    }
                }
            }
        }

        // Repair missing or explicitly-overridden MCP entries
        let mcp_ids: Vec<String> = config.mcp_servers.keys().cloned().collect();
        for mcp_id in mcp_ids {
            let Some(declared) = config.mcp_servers.get(&mcp_id).cloned() else {
                continue;
            };
            for &agent in &declared.agents {
                if !target_agents.contains(&agent) || broken_agents.contains(&agent) {
                    continue;
                }
                if declared.transport == McpTransport::Sse && !agent.supports_sse() {
                    continue;
                }
                let Ok(host_map) = adapter_for(agent).read_mcp_servers_detailed(paths) else {
                    continue;
                };
                match host_map.get(&mcp_id) {
                    None => {
                        adapter_for(agent).upsert_or_remove_mcp(
                            paths,
                            &mcp_id,
                            Some(&declared),
                            retention,
                        )?;
                        ledger.record_mcp(agent, &mcp_id);
                        report.repaired_items += 1;
                        dirty = true;
                    }
                    Some(actual)
                        if !actual.disabled
                            && !actual.entry.matches_for_agent(&declared, agent) =>
                    {
                        if options.conflict_strategy == ConflictStrategy::PreferPreen {
                            adapter_for(agent).upsert_or_remove_mcp(
                                paths,
                                &mcp_id,
                                Some(&declared),
                                retention,
                            )?;
                            ledger.record_mcp(agent, &mcp_id);
                            report.repaired_items += 1;
                            dirty = true;
                        } else {
                            report.skipped_conflicts.push(AutoConfigConflict {
                                kind: AutoConfigAssetKind::Mcp,
                                id: mcp_id.clone(),
                                agent,
                                universal_target: false,
                                existing_summary: declared.endpoint_summary(),
                                incoming_summary: actual.entry.endpoint_summary(),
                                reason: "宿主 MCP 配置已被手动修改，默认不覆盖".to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // 4. Fan-out distribution (`Distribute` mode)
    if options.sync_to_detected_agents {
        let skill_ids: Vec<String> = config.skills.keys().cloned().collect();
        for skill_id in skill_ids {
            let Some(entry) = config.skills.get(&skill_id).cloned() else {
                continue;
            };
            for &agent in &target_agents {
                if !agent.supports_skills() || entry.agents.contains(&agent) {
                    continue;
                }
                if entry.universal && agent.supports_universal_skills() {
                    continue;
                }
                match set_skill_target_enabled(
                    paths,
                    &mut config.skills,
                    &config.skill_sources,
                    &mut ledger.skill_mounts,
                    &mut ledger.managed_skills,
                    policy,
                    &skill_id,
                    SkillTarget::Agent(agent),
                    true,
                ) {
                    Ok(_) => {
                        report.synced_skills += 1;
                        dirty = true;
                    }
                    Err(err) => {
                        report.warnings.push(format!(
                            "分发技能 `{skill_id}` 至 {} 时跳过：{err:#}",
                            agent.display_name()
                        ));
                    }
                }
            }
        }

        let mcp_ids: Vec<String> = config.mcp_servers.keys().cloned().collect();
        for mcp_id in mcp_ids {
            let Some(entry) = config.mcp_servers.get(&mcp_id).cloned() else {
                continue;
            };
            for &agent in &target_agents {
                if broken_agents.contains(&agent)
                    || !agent.supports_mcp()
                    || entry.agents.contains(&agent)
                {
                    continue;
                }
                if entry.transport == McpTransport::Sse && !agent.supports_sse() {
                    continue;
                }
                if let Ok(host_map) = adapter_for(agent).read_mcp_servers_detailed(paths)
                    && let Some(existing_host) = host_map.get(&mcp_id)
                    && !existing_host.entry.matches_for_agent(&entry, agent)
                    && options.conflict_strategy != ConflictStrategy::PreferPreen
                {
                    continue;
                }
                adapter_for(agent).upsert_or_remove_mcp(paths, &mcp_id, Some(&entry), retention)?;
                ledger.record_mcp(agent, &mcp_id);
                if let Some(m) = config.mcp_servers.get_mut(&mcp_id) {
                    m.agents.insert(agent);
                }
                report.synced_mcps += 1;
                dirty = true;
            }
        }
    }

    // Collect newly created config backups
    for &agent in &target_agents {
        let cfg = adapter_for(agent).config_path(paths);
        if let Some(latest) = latest_backup_for(&cfg, &paths.agent_backup_dir(agent)) {
            let prev = prev_backups.get(&agent).and_then(|p| p.as_ref());
            if prev != Some(&latest.path) {
                report.backups_created.push(latest.path);
            }
        }
    }

    // 5. Self-heal stale ownership/config bindings left behind by previously installed clients
    //    that are now uninstalled (`!detected`) during `DetectedOnly` syncs.
    if matches!(options.scope, AgentScope::DetectedOnly)
        && prune_stale_undetected_bindings(paths, &scan, config, ledger)
    {
        dirty = true;
    }

    if dirty {
        ledger.save(paths)?;
        config.save(paths)?;
    }

    Ok(report)
}

/// Detaches an uninstalled or reset Agent (`AgentId`) from `preen.toml` and `state.json`,
/// safely unlinking any remaining Preen-owned skill symlinks without touching unowned files.
pub fn detach_agent_bindings(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    agent: AgentId,
) -> Result<bool> {
    let policy = config.settings.mount_policy;
    let mut changed = false;

    let skill_ids: Vec<String> = config.skills.keys().cloned().collect();
    for skill_id in skill_ids {
        let in_cfg = config
            .skills
            .get(&skill_id)
            .is_some_and(|e| e.agents.contains(&agent));
        let in_ledger = ledger.owns_skill(agent, &skill_id);
        if !in_cfg && !in_ledger {
            continue;
        }
        if agent.supports_skills() {
            let _ = set_skill_target_enabled(
                paths,
                &mut config.skills,
                &config.skill_sources,
                &mut ledger.skill_mounts,
                &mut ledger.managed_skills,
                policy,
                &skill_id,
                SkillTarget::Agent(agent),
                false,
            );
        }
        ledger.unrecord_skill(agent, &skill_id);
        if let Some(entry) = config.skills.get_mut(&skill_id) {
            entry.agents.remove(&agent);
        }
        changed = true;
    }

    for entry in config.mcp_servers.values_mut() {
        if entry.agents.remove(&agent) {
            changed = true;
        }
    }
    if ledger.managed_mcps.remove(&agent).is_some() {
        changed = true;
    }

    if changed {
        ledger.save(paths)?;
        config.save(paths)?;
    }
    Ok(changed)
}

fn prune_stale_undetected_bindings(
    paths: &PreenPaths,
    scan: &HostScanReport,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
) -> bool {
    let policy = config.settings.mount_policy;
    let live_host = !paths.is_sandboxed();
    let mut changed = false;

    for s in &scan.agents {
        if s.detected {
            continue;
        }
        let agent = s.agent;

        let skill_ids: Vec<String> = config.skills.keys().cloned().collect();
        for skill_id in skill_ids {
            if !ledger.owns_skill(agent, &skill_id) {
                continue;
            }
            let mount_missing = adapter_for(agent)
                .skills_dir(paths)
                .is_none_or(|dir| fs::symlink_metadata(dir.join(&skill_id)).is_err());
            if live_host || mount_missing {
                if live_host && !mount_missing && agent.supports_skills() {
                    let _ = set_skill_target_enabled(
                        paths,
                        &mut config.skills,
                        &config.skill_sources,
                        &mut ledger.skill_mounts,
                        &mut ledger.managed_skills,
                        policy,
                        &skill_id,
                        SkillTarget::Agent(agent),
                        false,
                    );
                }
                ledger.unrecord_skill(agent, &skill_id);
                if let Some(entry) = config.skills.get_mut(&skill_id) {
                    entry.agents.remove(&agent);
                }
                changed = true;
            }
        }

        let mcp_ids: Vec<String> = config.mcp_servers.keys().cloned().collect();
        let cfg_missing = !adapter_for(agent).config_path(paths).exists();
        for mcp_id in mcp_ids {
            if !ledger.owns_mcp(agent, &mcp_id) {
                continue;
            }
            if live_host || cfg_missing {
                ledger.unrecord_mcp(agent, &mcp_id);
                if let Some(entry) = config.mcp_servers.get_mut(&mcp_id) {
                    entry.agents.remove(&agent);
                }
                changed = true;
            }
        }
    }

    changed
}

/// Safe single-call QuickSync hook for Tray (`QuickAutoSync`), GUI, and default `preen auto`:
/// detects installed Agents, non-destructively imports non-conflicting unmanaged assets, and
/// repairs missing/drifted managed mounts & MCP entries without cross-agent fan-out surprises.
pub fn auto_configure_or_sync_all(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
) -> Result<AutoConfigureReport> {
    let opts = AutoConfigureOptions::quick_sync();
    execute_auto_configure(paths, config, ledger, &opts)
}

/// Full fan-out distribution across all detected & capability-compatible Agents (supports dry-run).
pub fn sync_all_detected(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    dry_run: bool,
) -> Result<AutoConfigureReport> {
    let mut opts = AutoConfigureOptions::distribute();
    opts.dry_run = dry_run;
    execute_auto_configure(paths, config, ledger, &opts)
}

fn resolve_target_agents(scan: &HostScanReport, scope: &AgentScope) -> BTreeSet<AgentId> {
    match scope {
        AgentScope::DetectedOnly => scan.detected_agent_set(),
        AgentScope::All => AgentId::ALL.into_iter().collect(),
        AgentScope::Selected(set) => set.clone(),
    }
}

fn unique_renamed_slug(
    base: &str,
    agent: AgentId,
    existing: &BTreeMap<String, (SkillEntry, Option<PathBuf>, Option<String>)>,
) -> String {
    let first = format!("{base}-{}", agent.short_alias());
    if !existing.contains_key(&first) {
        return first;
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{base}-{}-{n}", agent.short_alias());
        if !existing.contains_key(&cand) {
            return cand;
        }
        n += 1;
    }
}

fn unique_renamed_skill_key(
    base: &str,
    agent: AgentId,
    existing: &BTreeMap<String, SkillEntry>,
) -> String {
    let first = format!("{base}-{}", agent.short_alias());
    if !existing.contains_key(&first) {
        return first;
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{base}-{}-{n}", agent.short_alias());
        if !existing.contains_key(&cand) {
            return cand;
        }
        n += 1;
    }
}

fn unique_renamed_mcp_key(
    base: &str,
    agent: AgentId,
    existing: &BTreeMap<String, McpServerEntry>,
) -> String {
    let first = format!("{base}-{}", agent.short_alias());
    if !existing.contains_key(&first) {
        return first;
    }
    let mut n = 2usize;
    loop {
        let cand = format!("{base}-{}-{n}", agent.short_alias());
        if !existing.contains_key(&cand) {
            return cand;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    #[test]
    fn lossless_in_place_apply_preserves_codex_comments_and_claude_unmanaged_fields() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Seed handwritten Codex config with comments & unmanaged MCP
        let codex_cfg = paths.home_dir.join(".codex").join("config.toml");
        fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
        let original_codex = r#"# User's handwritten Codex comment
model = "gpt-5"

[mcp_servers.handwritten]
# Keep this comment untouched
command = "node"
args = ["custom.js"]
"#;
        fs::write(&codex_cfg, original_codex).unwrap();

        // Seed handwritten Claude config with top-level session keys & unmanaged MCP
        let claude_cfg = paths.home_dir.join(".claude.json");
        let original_claude = r#"{
  "numStartups": 42,
  "theme": "dark",
  "mcpServers": {
    "external-db": {
      "type": "stdio",
      "command": "pg-mcp"
    }
  }
}
"#;
        fs::write(&claude_cfg, original_claude).unwrap();

        let mut config = PreenConfig::default();
        let mut ledger = OwnershipLedger::default();

        // Register and enable `gateway` on both Claude Code and Codex
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".into(),
            "Bearer ${env:GATEWAY_MCP_TOKEN}".into(),
        );
        let gateway_entry = McpServerEntry {
            transport: McpTransport::Http,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some("http://127.0.0.1:8787/mcp".into()),
            headers,
            agents: [AgentId::ClaudeCode, AgentId::Codex].into_iter().collect(),
            description: Some("Remote MCP gateway".into()),
        };
        upsert_managed_mcp(&paths, &mut config, &mut ledger, "gateway", gateway_entry).unwrap();

        let codex_after_enable = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_after_enable.contains("# User's handwritten Codex comment"));
        assert!(codex_after_enable.contains("# Keep this comment untouched"));
        assert!(codex_after_enable.contains("[mcp_servers.handwritten]"));
        assert!(codex_after_enable.contains("[mcp_servers.gateway]"));
        assert!(codex_after_enable.contains("bearer_token_env_var = \"GATEWAY_MCP_TOKEN\""));
        assert!(codex_after_enable.contains("http://127.0.0.1:8787/mcp"));

        let claude_after_enable = fs::read_to_string(&claude_cfg).unwrap();
        assert!(claude_after_enable.contains("\"numStartups\": 42"));
        assert!(claude_after_enable.contains("\"external-db\""));
        assert!(claude_after_enable.contains("\"gateway\""));
        // Claude receives native `${GATEWAY_MCP_TOKEN}` syntax
        assert!(claude_after_enable.contains("Bearer ${GATEWAY_MCP_TOKEN}"));

        // Scan should detect 2 unmanaged MCPs (`external-db` & `handwritten`) and 0 drift
        let scan = scan_host_agents(&paths, &mut config, &mut ledger, None).unwrap();
        assert_eq!(scan.total_unmanaged, 2);
        assert_eq!(scan.total_drifted_mcps, 0);

        // Disable `gateway` on Codex & Claude -> handwritten entries & comments stay 100% intact!
        let both: BTreeSet<AgentId> = [AgentId::ClaudeCode, AgentId::Codex].into_iter().collect();
        set_mcp_agents_enabled(&paths, &mut config, &mut ledger, "gateway", &both, false).unwrap();

        let codex_after_disable = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_after_disable.contains("# User's handwritten Codex comment"));
        assert!(codex_after_disable.contains("[mcp_servers.handwritten]"));
        assert!(!codex_after_disable.contains("[mcp_servers.gateway]"));

        let claude_after_disable = fs::read_to_string(&claude_cfg).unwrap();
        assert!(claude_after_disable.contains("\"numStartups\": 42"));
        assert!(claude_after_disable.contains("\"external-db\""));
        assert!(!claude_after_disable.contains("\"gateway\""));
    }

    #[test]
    fn auto_configure_detects_mcp_conflict_without_clobbering_under_skip_strategy() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Seed divergent `github` MCP definitions in Claude Code vs Cursor
        let claude_cfg = adapter_for(AgentId::ClaudeCode).config_path(&paths);
        fs::create_dir_all(claude_cfg.parent().unwrap()).unwrap();
        fs::write(
            &claude_cfg,
            r#"{ "mcpServers": { "github": { "type": "stdio", "command": "npx", "args": ["-y", "gh-mcp"] } } }"#,
        )
        .unwrap();

        let cursor_cfg = adapter_for(AgentId::Cursor).config_path(&paths);
        fs::create_dir_all(cursor_cfg.parent().unwrap()).unwrap();
        fs::write(
            &cursor_cfg,
            r#"{ "mcpServers": { "github": { "url": "https://api.githubcopilot.com/mcp/" } } }"#,
        )
        .unwrap();

        let mut config = PreenConfig::default();
        let mut ledger = OwnershipLedger::default();

        // Dry-run detects 1 import + 1 conflict and touches nothing
        let mut dry_opts = AutoConfigureOptions::quick_sync();
        dry_opts.dry_run = true;
        let dry_report =
            execute_auto_configure(&paths, &mut config, &mut ledger, &dry_opts).unwrap();
        assert!(dry_report.dry_run);
        assert_eq!(dry_report.skipped_conflicts.len(), 1);
        assert!(config.mcp_servers.is_empty());

        // Real QuickSync imports Claude's `github` and leaves Cursor's divergent `github` intact!
        let report = auto_configure_or_sync_all(&paths, &mut config, &mut ledger).unwrap();
        assert_eq!(report.imported_mcps, vec!["github"]);
        assert_eq!(report.skipped_conflicts.len(), 1);
        assert_eq!(report.skipped_conflicts[0].agent, AgentId::Cursor);
        assert!(
            config.mcp_servers["github"]
                .agents
                .contains(&AgentId::ClaudeCode)
        );
        assert!(
            !config.mcp_servers["github"]
                .agents
                .contains(&AgentId::Cursor)
        );
        assert!(!ledger.owns_mcp(AgentId::Cursor, "github"));
    }

    #[test]
    fn delete_managed_skill_purge_never_deletes_external_dir_or_unrelated_store_files() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        let ext_pack = paths.home_dir.join("external-pack");
        let ext_skill_dir = ext_pack.join("shared-tool");
        fs::create_dir_all(&ext_skill_dir).unwrap();
        fs::write(
            ext_skill_dir.join("SKILL.md"),
            "---\nname: shared-tool\n---\n# Ext\n",
        )
        .unwrap();

        // Also seed a same-named directory in Preen's store to ensure `ExternalDir` purge doesn't touch it
        let unrelated_store = paths.skills_store_dir().join("shared-tool");
        fs::create_dir_all(&unrelated_store).unwrap();
        fs::write(unrelated_store.join("SKILL.md"), "# Unrelated store copy\n").unwrap();

        let mut config = PreenConfig::default();
        config
            .add_skill_source(
                &paths,
                "~/external-pack",
                Some("Ext Pack"),
                crate::core::model::SkillSourceDirKind::Directory,
                false,
                2,
            )
            .unwrap();
        config.skills.insert(
            "shared-tool".into(),
            SkillEntry {
                source: crate::core::model::SkillSource::ExternalDir {
                    source_id: "ext-pack".into(),
                    rel_path: "shared-tool".into(),
                },
                agents: BTreeSet::new(),
                universal: false,
                tags: Vec::new(),
                description: None,
            },
        );
        let mut ledger = OwnershipLedger::default();

        delete_managed_skill(&paths, &mut config, &mut ledger, "shared-tool", true).unwrap();
        assert!(!config.skills.contains_key("shared-tool"));
        assert!(ext_skill_dir.join("SKILL.md").is_file());
        assert!(unrelated_store.join("SKILL.md").is_file());
    }

    #[test]
    fn auto_configure_plans_and_resolves_bound_unmanaged_skill_collisions() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Mark Cursor as detected
        let cursor_cfg = adapter_for(AgentId::Cursor).config_path(&paths);
        fs::create_dir_all(cursor_cfg.parent().unwrap()).unwrap();
        fs::write(&cursor_cfg, r#"{ "mcpServers": {} }"#).unwrap();

        // Seed two managed skills in Preen store, BOTH already listing `Cursor` in `entry.agents`,
        // while `state.json` (`ledger`) has NO ownership record for Cursor's local copies:
        // 1) `same-skill`: identical SKILL.md content in `~/.cursor/skills/same-skill`
        // 2) `diff-skill`: different SKILL.md content in `~/.cursor/skills/diff-skill`
        let cursor_skills = adapter_for(AgentId::Cursor).skills_dir(&paths).unwrap();
        for (id, store_body, cursor_body) in [
            (
                "same-skill",
                "---\nname: same-skill\n---\n# Identical Body\n",
                "---\nname: same-skill\n---\n# Identical Body\n",
            ),
            (
                "diff-skill",
                "---\nname: diff-skill\n---\n# Store Version\n",
                "---\nname: diff-skill\n---\n# Divergent Host Version\n",
            ),
        ] {
            let store_dir = paths.skills_store_dir().join(id);
            fs::create_dir_all(&store_dir).unwrap();
            fs::write(store_dir.join("SKILL.md"), store_body).unwrap();

            let host_dir = cursor_skills.join(id);
            fs::create_dir_all(&host_dir).unwrap();
            fs::write(host_dir.join("SKILL.md"), cursor_body).unwrap();
        }

        let mut config = PreenConfig::default();
        for id in ["same-skill", "diff-skill"] {
            config.skills.insert(
                id.into(),
                SkillEntry {
                    source: crate::core::model::SkillSource::Local {
                        path: format!("skills/{id}"),
                    },
                    agents: BTreeSet::from([AgentId::Cursor]),
                    universal: false,
                    tags: Vec::new(),
                    description: None,
                },
            );
        }
        let mut ledger = OwnershipLedger::default();

        // Scan reports 2 drifted skills (`pending_attention_count() == 2`)
        let scan_before = inspect_host_agents(&paths, &config, &ledger);
        assert_eq!(scan_before.pending_attention_count(), 2);

        // Dry-run QuickSync MUST surface BOTH items (1 adopt/repair action + 1 conflict), NEVER empty!
        let mut opts = AutoConfigureOptions::quick_sync();
        opts.dry_run = true;
        let plan = plan_auto_configure(&paths, &config, &ledger, &opts).unwrap();
        assert_eq!(plan.actions.len(), 1);
        assert_eq!(plan.actions[0].id, "same-skill");
        assert_eq!(plan.actions[0].kind, PlannedActionKind::RepairSkillMount);
        assert_eq!(plan.conflicts.len(), 1);
        assert_eq!(plan.conflicts[0].id, "diff-skill");

        // Executing QuickSync (`Skip` conflict strategy) adopts `same-skill` into a managed mount
        // and preserves `diff-skill` untouched (`pending_attention_count()` drops 2 -> 1)
        let rep1 = auto_configure_or_sync_all(&paths, &mut config, &mut ledger).unwrap();
        assert_eq!(rep1.repaired_items, 1);
        assert_eq!(rep1.skipped_conflicts.len(), 1);
        let scan_mid = inspect_host_agents(&paths, &config, &ledger);
        assert_eq!(scan_mid.pending_attention_count(), 1);

        // Switching conflict strategy to `PreferPreen` backs up host `diff-skill` and mounts Preen's version
        let mut prefer_preen_opts = AutoConfigureOptions::quick_sync();
        prefer_preen_opts.conflict_strategy = ConflictStrategy::PreferPreen;
        let rep2 =
            execute_auto_configure(&paths, &mut config, &mut ledger, &prefer_preen_opts).unwrap();
        assert_eq!(rep2.repaired_items, 1);
        assert!(!rep2.backups_created.is_empty());

        let scan_after = inspect_host_agents(&paths, &config, &ledger);
        assert_eq!(scan_after.pending_attention_count(), 0);
    }

    #[test]
    fn quick_sync_and_scan_never_include_or_resurrect_uninstalled_agents() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // 1. Seed Codex (stays installed) and Cursor (will be uninstalled/cleaned)
        let codex_cfg = adapter_for(AgentId::Codex).config_path(&paths);
        fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
        fs::write(&codex_cfg, "model = \"gpt-5\"\n").unwrap();

        let cursor_cfg = adapter_for(AgentId::Cursor).config_path(&paths);
        fs::create_dir_all(cursor_cfg.parent().unwrap()).unwrap();
        fs::write(&cursor_cfg, r#"{ "mcpServers": {} }"#).unwrap();

        let skill_dir = paths.home_dir.join(".skillshub").join("web-guide");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: web-guide\n---\n# Web Guide\n",
        )
        .unwrap();

        let mut config = PreenConfig::default();
        let mut ledger = OwnershipLedger::default();

        config.skills.insert(
            "web-guide".into(),
            SkillEntry {
                source: crate::core::model::SkillSource::Local {
                    path: "~/.skillshub/web-guide".into(),
                },
                agents: BTreeSet::new(),
                universal: true,
                tags: Vec::new(),
                description: None,
            },
        );
        set_skill_targets(
            &paths,
            &mut config,
            &mut ledger,
            "web-guide",
            true,
            BTreeSet::from([AgentId::Codex, AgentId::Cursor]),
        )
        .unwrap();

        upsert_managed_mcp(
            &paths,
            &mut config,
            &mut ledger,
            "dbx",
            McpServerEntry {
                transport: McpTransport::Stdio,
                command: Some("/opt/dbx-mcp".into()),
                agents: BTreeSet::from([AgentId::Codex, AgentId::Cursor, AgentId::ClaudeCode]),
                ..Default::default()
            },
        )
        .unwrap();

        // 2. User uninstalls & cleans Cursor and Claude Code (`~/.cursor`, `~/.claude`, `~/.claude.json` removed)
        let _ = fs::remove_dir_all(paths.home_dir.join(".cursor"));
        let _ = fs::remove_dir_all(paths.home_dir.join(".claude"));
        let _ = fs::remove_file(paths.home_dir.join(".claude.json"));

        // 3. Host scan must treat Cursor & Claude Code as NotFound with ZERO drift / pending count
        let scan = inspect_host_agents(&paths, &config, &ledger);
        let cursor_sum = scan
            .agents
            .iter()
            .find(|a| a.agent == AgentId::Cursor)
            .unwrap();
        assert!(!cursor_sum.detected);
        assert!(cursor_sum.drifted_skills.is_empty());
        assert!(cursor_sum.drifted_mcps.is_empty());
        assert_eq!(scan.pending_attention_count(), 0);

        // 4. Dry-run QuickSync and Distribute must include ZERO actions for uninstalled Cursor / Claude Code
        let quick_plan = plan_auto_configure(
            &paths,
            &config,
            &ledger,
            &AutoConfigureOptions::quick_sync(),
        )
        .unwrap();
        assert!(quick_plan.actions.is_empty());
        assert!(!quick_plan.affected_agents.contains(&AgentId::Cursor));
        assert!(!quick_plan.affected_agents.contains(&AgentId::ClaudeCode));

        let dist_plan = plan_auto_configure(
            &paths,
            &config,
            &ledger,
            &AutoConfigureOptions::distribute(),
        )
        .unwrap();
        assert!(
            dist_plan
                .actions
                .iter()
                .all(|a| a.agent == AgentId::Codex || a.universal_target)
        );

        // 5. Also break Universal mount (`~/.agents/skills/web-guide`) -> verify Universal action is
        //    flagged `universal_target == true` without adding uninstalled `ClaudeCode` to `affected_agents`
        fs::remove_dir_all(paths.universal_skills_dir().join("web-guide"))
            .or_else(|_| fs::remove_file(paths.universal_skills_dir().join("web-guide")))
            .unwrap();
        let univ_plan = plan_auto_configure(
            &paths,
            &config,
            &ledger,
            &AutoConfigureOptions::quick_sync(),
        )
        .unwrap();
        assert_eq!(univ_plan.actions.len(), 1);
        assert!(univ_plan.actions[0].universal_target);
        assert!(univ_plan.affected_agents.is_empty());

        // 6. Executing QuickSync repairs Universal mount, NEVER recreates `~/.cursor` or `~/.claude`,
        //    and self-heals stale uninstalled bindings from `config` & `ledger`!
        let rep = auto_configure_or_sync_all(&paths, &mut config, &mut ledger).unwrap();
        assert_eq!(rep.repaired_items, 1);
        assert!(paths.universal_skills_dir().join("web-guide").exists());
        assert!(!paths.home_dir.join(".cursor").exists());
        assert!(!paths.home_dir.join(".claude").exists());
        assert!(!paths.home_dir.join(".claude.json").exists());
        assert!(!config.skills["web-guide"].agents.contains(&AgentId::Cursor));
        assert!(!config.mcp_servers["dbx"].agents.contains(&AgentId::Cursor));
        assert!(!ledger.owns_skill(AgentId::Cursor, "web-guide"));
        assert!(!ledger.owns_mcp(AgentId::Cursor, "dbx"));
    }

    #[cfg(unix)]
    #[test]
    fn consolidate_skill_materializes_external_skillshub_symlinks_into_dot_agents_skills() {
        use crate::core::model::SkillSource;
        use crate::core::skill_catalog::{SkillAttribution, build_skill_catalog};

        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Simulate `~/.skillshub/quaker` referenced via symlinks in both `~/.agents/skills/quaker`
        // and `~/.codex/skills/quaker`
        let hub_skill = paths.home_dir.join(".skillshub").join("quaker");
        fs::create_dir_all(&hub_skill).unwrap();
        fs::write(
            hub_skill.join("SKILL.md"),
            "---\nname: quaker\ndescription: Manage Quaker projects\n---\n# Quaker\n",
        )
        .unwrap();

        let univ_link = paths.skills_store_dir().join("quaker");
        std::os::unix::fs::symlink(&hub_skill, &univ_link).unwrap();

        let codex_dir = paths.home_dir.join(".codex");
        fs::create_dir_all(codex_dir.join("skills")).unwrap();
        fs::write(codex_dir.join("config.toml"), "model = \"gpt-5\"\n").unwrap();
        let codex_link = codex_dir.join("skills").join("quaker");
        std::os::unix::fs::symlink(&hub_skill, &codex_link).unwrap();

        let mut config = PreenConfig::default();
        config.skills.insert(
            "quaker".to_string(),
            SkillEntry {
                source: SkillSource::Local {
                    path: "~/.skillshub/quaker".to_string(),
                },
                agents: [AgentId::Codex].into_iter().collect(),
                universal: true,
                tags: Vec::new(),
                description: Some("Manage Quaker projects".to_string()),
            },
        );
        let mut ledger = OwnershipLedger::default();

        // Before consolidation: catalog accurately attributes it as `ManagedLocalExternal` (`~/.skillshub`)
        let snap_before = build_skill_catalog(&paths, &config.skills, &config.skill_sources);
        let item_before = snap_before
            .skills
            .iter()
            .find(|s| s.id == "quaker")
            .unwrap();
        assert_eq!(
            item_before.attribution,
            SkillAttribution::ManagedLocalExternal {
                short_path: "~/.skillshub".to_string()
            }
        );

        // Consolidate into `~/.agents/skills/quaker`
        let migrated =
            consolidate_skill_to_standard_store(&paths, &mut config, &mut ledger, "quaker")
                .unwrap();
        assert!(migrated);

        // `~/.agents/skills/quaker` is now a real materialized directory (not a symlink),
        // `~/.skillshub/quaker` remains untouched, and `~/.codex/skills/quaker` now points to `~/.agents/skills/quaker`!
        let univ_meta = fs::symlink_metadata(&univ_link).unwrap();
        assert!(univ_meta.is_dir() && !univ_meta.file_type().is_symlink());
        assert!(hub_skill.join("SKILL.md").is_file());
        assert_eq!(
            fs::canonicalize(&codex_link).unwrap(),
            fs::canonicalize(&univ_link).unwrap()
        );
        assert_eq!(
            config.skills["quaker"].source,
            SkillSource::Local {
                path: "skills/quaker".to_string()
            }
        );

        let snap_after = build_skill_catalog(&paths, &config.skills, &config.skill_sources);
        let item_after = snap_after.skills.iter().find(|s| s.id == "quaker").unwrap();
        assert_eq!(item_after.attribution, SkillAttribution::ManagedStore);

        // Second call is an idempotent no-op
        assert!(
            !consolidate_skill_to_standard_store(&paths, &mut config, &mut ledger, "quaker")
                .unwrap()
        );
    }

    #[test]
    fn install_or_update_builtin_preen_skill_materializes_valid_skill_and_mounts_detected() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        // Simulate detected Codex & Claude Code
        fs::create_dir_all(paths.home_dir.join(".codex")).unwrap();
        fs::create_dir_all(paths.home_dir.join(".claude")).unwrap();

        let mut config = PreenConfig::default();
        let mut ledger = OwnershipLedger::default();

        let (md_path, enabled_agents) =
            install_or_update_builtin_preen_skill(&paths, &mut config, &mut ledger, true).unwrap();
        assert!(md_path.is_file());
        assert!(enabled_agents.contains(&AgentId::Codex));
        assert!(enabled_agents.contains(&AgentId::ClaudeCode));
        assert!(
            paths
                .home_dir
                .join(".codex/skills/preen/SKILL.md")
                .is_file()
        );
        assert!(
            paths
                .home_dir
                .join(".claude/skills/preen/SKILL.md")
                .is_file()
        );

        let entry = config.skills.get(BUILTIN_PREEN_SKILL_ID).unwrap();
        assert!(entry.universal);
        assert!(
            entry
                .description
                .as_deref()
                .unwrap_or_default()
                .contains("Preen")
        );
    }
}
