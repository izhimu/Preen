//! Instant non-destructive in-place apply engine (`core::apply`) and host Agent scanner (`scan`).

use std::{
    collections::BTreeSet,
    fs,
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::{
    adapters::adapter_for,
    core::{
        model::{AgentId, McpServerEntry},
        registry::{OwnershipLedger, PreenConfig},
        skill_store::{
            import_local_skill_dir, inspect_skill, refresh_git_skill_files, remove_stored_skill,
        },
    },
    platform::{
        PreenPaths, mount_skill_directory, unmount_skill_directory, validate_safe_slug,
    },
};

#[derive(Clone, Debug, Serialize)]
pub struct AgentScanSummary {
    pub agent: AgentId,
    pub display_name: &'static str,
    pub detected: bool,
    pub config_path: PathBuf,
    pub skills_dir: PathBuf,
    pub managed_skills: Vec<String>,
    pub unmanaged_skills: Vec<String>,
    pub managed_mcps: Vec<String>,
    pub unmanaged_mcps: Vec<String>,
    pub has_backup: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct HostScanReport {
    pub agents: Vec<AgentScanSummary>,
    pub imported_skills: Vec<String>,
    pub imported_mcps: Vec<String>,
    pub total_unmanaged: usize,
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
    let policy = config.settings.mount_policy;
    let entry_clone = config
        .skills
        .get(skill_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的技能 `{skill_id}`"))?;
    let info = inspect_skill(paths, skill_id, &entry_clone);
    if enabled && !info.exists_on_disk {
        bail!(
            "技能 `{skill_id}` 的源目录不存在 SKILL.md：{}",
            info.resolved_dir.display()
        );
    }

    for &agent in agents {
        let adapter = adapter_for(agent);
        let target_skill_path = adapter.skills_dir(paths).join(skill_id);
        let owned = ledger.owns_skill(agent, skill_id) || entry_clone.agents.contains(&agent);
        if enabled {
            mount_skill_directory(
                &info.resolved_dir,
                &target_skill_path,
                skill_id,
                policy,
                owned,
            )?;
            ledger.record_skill(agent, skill_id);
            if let Some(entry) = config.skills.get_mut(skill_id) {
                entry.agents.insert(agent);
            }
        } else {
            unmount_skill_directory(&target_skill_path, skill_id, owned)?;
            ledger.unrecord_skill(agent, skill_id);
            if let Some(entry) = config.skills.get_mut(skill_id) {
                entry.agents.remove(&agent);
            }
        }
    }

    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Unmounts a Skill from all enabled Agents and removes it from `preen.toml` (and unified store).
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
    let mut target_agents = entry.agents.clone();
    for agent in AgentId::ALL {
        if ledger.owns_skill(agent, skill_id) {
            target_agents.insert(agent);
        }
    }
    for agent in target_agents {
        let target_path = adapter_for(agent).skills_dir(paths).join(skill_id);
        let _ = unmount_skill_directory(&target_path, skill_id, true);
        ledger.unrecord_skill(agent, skill_id);
    }
    config.skills.remove(skill_id);
    if delete_store_files {
        remove_stored_skill(paths, skill_id)?;
    }
    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Pulls the latest upstream commit for a Git-backed Skill and refreshes any copied Agent mounts.
pub fn update_managed_git_skill(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &OwnershipLedger,
    skill_id: &str,
) -> Result<Option<String>> {
    validate_safe_slug(skill_id)?;
    let policy = config.settings.mount_policy;
    let mut entry = config
        .skills
        .get(skill_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的技能 `{skill_id}`"))?;
    let updated_sha = refresh_git_skill_files(paths, skill_id, &mut entry)?;
    if updated_sha.is_some() {
        let info = inspect_skill(paths, skill_id, &entry);
        for &agent in &entry.agents {
            let target_path = adapter_for(agent).skills_dir(paths).join(skill_id);
            let is_symlink = fs::symlink_metadata(&target_path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if !is_symlink {
                let owned = ledger.owns_skill(agent, skill_id) || entry.agents.contains(&agent);
                mount_skill_directory(&info.resolved_dir, &target_path, skill_id, policy, owned)?;
            }
        }
        config.skills.insert(skill_id.to_owned(), entry);
        config.save(paths)?;
    }
    Ok(updated_sha)
}

/// Adds or updates a managed MCP server definition and immediately synchronizes all affected Agents.
pub fn upsert_managed_mcp(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    server_id: &str,
    new_entry: McpServerEntry,
) -> Result<()> {
    validate_safe_slug(server_id)?;
    new_entry.validate()?;
    let retention = config.settings.backup_retention;
    let prev_agents = config
        .mcp_servers
        .get(server_id)
        .map(|e| e.agents.clone())
        .unwrap_or_default();

    // Update all currently enabled Agents in-place
    for &agent in &new_entry.agents {
        adapter_for(agent).upsert_or_remove_mcp(paths, server_id, Some(&new_entry), retention)?;
        ledger.record_mcp(agent, server_id);
    }

    // Remove from any previously enabled Agents that were unchecked
    for &removed_agent in prev_agents.difference(&new_entry.agents) {
        if ledger.owns_mcp(removed_agent, server_id) || prev_agents.contains(&removed_agent) {
            adapter_for(removed_agent).upsert_or_remove_mcp(
                paths,
                server_id,
                None,
                retention,
            )?;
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
    validate_safe_slug(server_id)?;
    let retention = config.settings.backup_retention;
    let entry_snapshot = config
        .mcp_servers
        .get(server_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的 MCP 服务 `{server_id}`"))?;

    for &agent in agents {
        let adapter = adapter_for(agent);
        if enabled {
            adapter.upsert_or_remove_mcp(paths, server_id, Some(&entry_snapshot), retention)?;
            ledger.record_mcp(agent, server_id);
            if let Some(entry) = config.mcp_servers.get_mut(server_id) {
                entry.agents.insert(agent);
            }
        } else {
            let owned =
                ledger.owns_mcp(agent, server_id) || entry_snapshot.agents.contains(&agent);
            if owned {
                adapter.upsert_or_remove_mcp(paths, server_id, None, retention)?;
            }
            ledger.unrecord_mcp(agent, server_id);
            if let Some(entry) = config.mcp_servers.get_mut(server_id) {
                entry.agents.remove(&agent);
            }
        }
    }

    ledger.save(paths)?;
    config.save(paths)?;
    Ok(())
}

/// Removes a managed MCP server from all enabled Agents and deletes it from `preen.toml`.
pub fn delete_managed_mcp(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    server_id: &str,
) -> Result<()> {
    validate_safe_slug(server_id)?;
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

/// Scans all supported local Agents for managed and external unmanaged Skills & MCP servers.
/// When `import_filter` is `Some(None)`, imports unmanaged assets from all Agents; when
/// `Some(Some(agent))`, imports unmanaged assets only from that specific Agent.
pub fn scan_host_agents(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    import_filter: Option<Option<AgentId>>,
) -> Result<HostScanReport> {
    let mut imported_skills = Vec::new();
    let mut imported_mcps = Vec::new();
    let mut dirty = false;

    if let Some(agent_scope) = import_filter {
        let policy = config.settings.mount_policy;
        for agent in AgentId::ALL {
            if agent_scope.is_some_and(|only| only != agent) {
                continue;
            }
            let adapter = adapter_for(agent);

            // 1. Import unmanaged Skills from this Agent
            for disc in adapter.scan_skills_dir(paths) {
                if validate_safe_slug(&disc.id).is_err() {
                    continue;
                }
                let already_managed =
                    config.skills.contains_key(&disc.id) || ledger.owns_skill(agent, &disc.id);
                if !already_managed {
                    if let Ok((imported_id, mut new_entry)) =
                        import_local_skill_dir(paths, &disc.path, Some(&disc.id), Vec::new())
                    {
                        new_entry.agents.insert(agent);
                        let stored_dir = paths.skills_store_dir().join(&imported_id);
                        // Convert standalone directory into a clean managed mount pointing to unified store
                        if !disc.is_symlink && stored_dir.join("SKILL.md").is_file() {
                            let _ = fs::remove_dir_all(&disc.path);
                            let _ = mount_skill_directory(
                                &stored_dir,
                                &disc.path,
                                &imported_id,
                                policy,
                                true,
                            );
                        }
                        config.skills.insert(imported_id.clone(), new_entry);
                        ledger.record_skill(agent, &imported_id);
                        imported_skills.push(imported_id);
                        dirty = true;
                    }
                } else if let Some(existing) = config.skills.get_mut(&disc.id)
                    && !existing.agents.contains(&agent)
                {
                    existing.agents.insert(agent);
                    ledger.record_skill(agent, &disc.id);
                    dirty = true;
                }
            }

            // 2. Import unmanaged MCP servers from this Agent
            if let Ok(found_mcps) = adapter.read_mcp_servers(paths) {
                for (mcp_id, mut mcp_entry) in found_mcps {
                    if validate_safe_slug(&mcp_id).is_err() {
                        continue;
                    }
                    if let Some(existing) = config.mcp_servers.get_mut(&mcp_id) {
                        if existing.agents.insert(agent) {
                            ledger.record_mcp(agent, &mcp_id);
                            dirty = true;
                        }
                    } else {
                        mcp_entry.agents.insert(agent);
                        config.mcp_servers.insert(mcp_id.clone(), mcp_entry);
                        ledger.record_mcp(agent, &mcp_id);
                        imported_mcps.push(mcp_id);
                        dirty = true;
                    }
                }
            }
        }
    }

    if dirty {
        ledger.save(paths)?;
        config.save(paths)?;
    }

    // Build fresh post-import summary across all 4 Agents
    let mut summaries = Vec::with_capacity(AgentId::ALL.len());
    let mut total_unmanaged = 0usize;

    for agent in AgentId::ALL {
        let adapter = adapter_for(agent);
        let detected = adapter.is_detected(paths);
        let config_path = adapter.config_path(paths);
        let skills_dir = adapter.skills_dir(paths);

        let mut managed_skills = Vec::new();
        let mut unmanaged_skills = Vec::new();
        for disc in adapter.scan_skills_dir(paths) {
            let is_managed = config
                .skills
                .get(&disc.id)
                .is_some_and(|s| s.agents.contains(&agent))
                || ledger.owns_skill(agent, &disc.id)
                || disc
                    .symlink_target
                    .as_ref()
                    .is_some_and(|t| t.starts_with(paths.skills_store_dir()));
            if is_managed {
                managed_skills.push(disc.id);
            } else {
                unmanaged_skills.push(disc.id);
            }
        }

        let mut managed_mcps = Vec::new();
        let mut unmanaged_mcps = Vec::new();
        if let Ok(found_mcps) = adapter.read_mcp_servers(paths) {
            for mcp_id in found_mcps.into_keys() {
                let is_managed = config
                    .mcp_servers
                    .get(&mcp_id)
                    .is_some_and(|m| m.agents.contains(&agent))
                    || ledger.owns_mcp(agent, &mcp_id);
                if is_managed {
                    managed_mcps.push(mcp_id);
                } else {
                    unmanaged_mcps.push(mcp_id);
                }
            }
        }

        total_unmanaged += unmanaged_skills.len() + unmanaged_mcps.len();
        summaries.push(AgentScanSummary {
            agent,
            display_name: agent.display_name(),
            detected,
            config_path,
            skills_dir,
            managed_skills,
            unmanaged_skills,
            managed_mcps,
            unmanaged_mcps,
            has_backup: adapter.latest_backup(paths).is_some(),
        });
    }

    Ok(HostScanReport {
        agents: summaries,
        imported_skills,
        imported_mcps,
        total_unmanaged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::McpTransport;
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

        // Register and enable `waldo` on both Claude Code and Codex
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".into(),
            "Bearer ${env:WALDO_MCP_TOKEN}".into(),
        );
        let waldo_entry = McpServerEntry {
            transport: McpTransport::Http,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            url: Some("http://127.0.0.1:8787/mcp".into()),
            headers,
            agents: [AgentId::ClaudeCode, AgentId::Codex].into_iter().collect(),
            description: Some("Waldo remote workspace gateway".into()),
        };
        upsert_managed_mcp(&paths, &mut config, &mut ledger, "waldo", waldo_entry).unwrap();

        let codex_after_enable = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_after_enable.contains("# User's handwritten Codex comment"));
        assert!(codex_after_enable.contains("# Keep this comment untouched"));
        assert!(codex_after_enable.contains("[mcp_servers.handwritten]"));
        assert!(codex_after_enable.contains("[mcp_servers.waldo]"));
        assert!(codex_after_enable.contains("http://127.0.0.1:8787/mcp"));

        let claude_after_enable = fs::read_to_string(&claude_cfg).unwrap();
        assert!(claude_after_enable.contains("\"numStartups\": 42"));
        assert!(claude_after_enable.contains("\"external-db\""));
        assert!(claude_after_enable.contains("\"waldo\""));

        // Scan should detect 2 unmanaged MCPs (`external-db` & `handwritten`) and 2 managed (`waldo`)
        let scan = scan_host_agents(&paths, &mut config, &mut ledger, None).unwrap();
        assert_eq!(scan.total_unmanaged, 2);

        // Disable `waldo` on Codex & Claude -> handwritten entries & comments stay 100% intact!
        let both: BTreeSet<AgentId> = [AgentId::ClaudeCode, AgentId::Codex].into_iter().collect();
        set_mcp_agents_enabled(&paths, &mut config, &mut ledger, "waldo", &both, false).unwrap();

        let codex_after_disable = fs::read_to_string(&codex_cfg).unwrap();
        assert!(codex_after_disable.contains("# User's handwritten Codex comment"));
        assert!(codex_after_disable.contains("[mcp_servers.handwritten]"));
        assert!(!codex_after_disable.contains("[mcp_servers.waldo]"));

        let claude_after_disable = fs::read_to_string(&claude_cfg).unwrap();
        assert!(claude_after_disable.contains("\"numStartups\": 42"));
        assert!(claude_after_disable.contains("\"external-db\""));
        assert!(!claude_after_disable.contains("\"waldo\""));
    }
}
