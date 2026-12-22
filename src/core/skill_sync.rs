//! Safe Skill sync, deployment, non-destructive external adoption, ownership-guarded mounting,
//! and drift detection / reconciliation across `~/.agents/skills` (universal) and per-Agent dirs.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::{
    adapters::adapter_for,
    core::{
        model::{
            AgentId, ManagedMountRecord, MountDriftStatus, MountPolicy, SkillEntry, SkillSource,
            SkillSourceDirConfig, SkillTarget,
        },
        skill_catalog::compute_skill_content_hash,
        skill_store::{
            find_skill_markdown_file, import_local_skill_dir, resolve_skill_entry_dir,
            slugify_skill_id, validate_skill_dir,
        },
    },
    platform::{
        AppliedMountKind, PreenPaths, copy_dir_recursive, expand_tilde, is_link_or_junction,
        mount_skill_directory, remove_entry_no_follow, unmount_skill_directory, validate_safe_slug,
    },
};

/// Ownership ledger map keyed by `target_ledger_key(target)` -> `skill_id` -> `ManagedMountRecord`.
pub type SkillMountLedger = BTreeMap<String, BTreeMap<String, ManagedMountRecord>>;

/// How an externally discovered Skill should be brought under Preen management.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptMode {
    /// Keep files in their existing external directory (zero copy; edits reflect live).
    #[default]
    LinkInPlace,
    /// Copy files into Preen's central store (`~/.local/share/preen/skills/<id>`) and optionally
    /// back up & relink an existing standalone Agent copy.
    CopyToStore,
}

/// Result of adopting an external Skill directory.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct AdoptSkillResult {
    pub skill_id: String,
    pub entry: SkillEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
    pub adopted_targets: Vec<SkillTarget>,
}

/// Drift inspection result for a single `(skill_id, target)` mount pair.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillDriftEntry {
    pub skill_id: String,
    pub target: SkillTarget,
    pub target_path: PathBuf,
    pub status: MountDriftStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_source: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_target: Option<PathBuf>,
    pub detail: String,
}

/// Aggregate drift report across all managed Skills and mount targets.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillDriftReport {
    pub items: Vec<SkillDriftEntry>,
    pub synced_count: usize,
    pub drifted_count: usize,
    pub inherited_count: usize,
}

impl SkillDriftReport {
    /// Returns only items requiring attention (excluding `Synced` and `InheritedViaUniversal`).
    pub fn drifted_items(&self) -> Vec<&SkillDriftEntry> {
        self.items
            .iter()
            .filter(|item| item.status.needs_attention())
            .collect()
    }
}

/// Single planned or executed drift reconciliation step.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillReconcileAction {
    pub skill_id: String,
    pub target: SkillTarget,
    pub target_path: PathBuf,
    pub previous_status: MountDriftStatus,
    pub action: String,
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregate result of `reconcile_skill_drift` (both dry-run and applied modes).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillReconcileReport {
    pub dry_run: bool,
    pub actions: Vec<SkillReconcileAction>,
    pub applied_count: usize,
    pub skipped_count: usize,
    pub error_count: usize,
}

/// Stable string key for persisting `SkillTarget` mounts in `state.json`.
pub fn target_ledger_key(target: SkillTarget) -> String {
    target.ledger_key()
}

/// Parses a persisted target key back into a `SkillTarget`.
pub fn parse_target_ledger_key(key: &str) -> Option<SkillTarget> {
    if key == "universal" {
        return Some(SkillTarget::Universal);
    }
    key.parse::<AgentId>().ok().map(SkillTarget::Agent)
}

/// Resolves the target `skills/` container directory for `SkillTarget`.
pub fn target_skills_dir(paths: &PreenPaths, target: SkillTarget) -> Option<PathBuf> {
    match target {
        SkillTarget::Universal => Some(paths.universal_skills_dir()),
        SkillTarget::Agent(agent) => adapter_for(agent).skills_dir(paths),
    }
}

/// Returns `true` if `skill_id` on `target` is tracked in either v2 `skill_mounts` or v1
/// `legacy_managed_skills`.
pub fn is_owned_in_ledger(
    skill_mounts: &SkillMountLedger,
    legacy_managed_skills: &BTreeMap<AgentId, BTreeSet<String>>,
    target: SkillTarget,
    skill_id: &str,
) -> bool {
    let key = target_ledger_key(target);
    if skill_mounts
        .get(&key)
        .is_some_and(|m| m.contains_key(skill_id))
    {
        return true;
    }
    match target {
        SkillTarget::Agent(agent) => legacy_managed_skills
            .get(&agent)
            .is_some_and(|set| set.contains(skill_id)),
        SkillTarget::Universal => false,
    }
}

/// Creates a timestamped backup copy of a standalone Skill directory inside
/// `backups/skills/<scope_label>/<skill_id>.<timestamp>` before destructive replacement.
pub fn backup_skill_dir(
    paths: &PreenPaths,
    scope_label: &str,
    skill_id: &str,
    dir: &Path,
) -> Result<PathBuf> {
    validate_safe_slug(skill_id)?;
    let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f").to_string();
    let backup_dest = paths
        .skill_backup_dir()
        .join(scope_label)
        .join(format!("{skill_id}.{stamp}"));
    copy_dir_recursive(dir, &backup_dest).with_context(|| {
        format!(
            "备份现有技能目录失败：{} -> {}",
            dir.display(),
            backup_dest.display()
        )
    })?;
    Ok(backup_dest)
}

/// Resolves a symlink target relative to its parent directory and canonicalizes if it exists.
fn resolve_symlink_target_path(link_path: &Path) -> Option<(PathBuf, Option<PathBuf>)> {
    let raw_target = fs::read_link(link_path).ok()?;
    let resolved = if raw_target.is_absolute() {
        raw_target
    } else {
        link_path
            .parent()
            .map(|p| p.join(&raw_target))
            .unwrap_or(raw_target)
    };
    let canonical = fs::canonicalize(&resolved).ok();
    Some((resolved, canonical))
}

/// Returns `true` when `target_path` IS the authoritative `source_dir` itself (a real non-symlink
/// directory canonicalizing to the same path as `source_dir`). Such paths must NEVER be deleted,
/// overwritten, or replaced with a self-symlink.
pub fn is_same_in_place_source_dir(target_path: &Path, source_dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(target_path) else {
        return false;
    };
    if is_link_or_junction(&meta) || !meta.is_dir() {
        return false;
    }
    matches!(
        (fs::canonicalize(target_path), fs::canonicalize(source_dir)),
        (Ok(a), Ok(b)) if a == b
    )
}

fn is_relocatable_store_skill(entry: &SkillEntry) -> bool {
    match &entry.source {
        crate::core::model::SkillSource::Git { .. } => true,
        crate::core::model::SkillSource::Local { path } => {
            let t = path.trim();
            !t.starts_with('~') && !Path::new(t).is_absolute()
        }
        crate::core::model::SkillSource::ExternalDir { .. } => false,
    }
}

fn relocate_directory_atomically(from: &Path, to: &Path) -> Result<()> {
    let parent = to.parent().context("目标技能目录缺少父目录")?;
    fs::create_dir_all(parent)?;
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let tmp = parent.join(format!(
        ".relocate-{}-{}.tmp",
        to.file_name().and_then(|n| n.to_str()).unwrap_or("skill"),
        std::process::id()
    ));
    if fs::symlink_metadata(&tmp).is_ok() {
        let _ = remove_entry_no_follow(&tmp);
    }
    copy_dir_recursive(from, &tmp)?;
    if fs::symlink_metadata(to).is_ok() {
        remove_entry_no_follow(to)?;
    }
    fs::rename(&tmp, to)?;
    remove_entry_no_follow(from)?;
    Ok(())
}

/// Checks whether `target_path` is safely owned by Preen (either recorded in ledger, or a symlink
/// pointing to `expected_source` or inside Preen's `skills_store_dir()`). Always returns `false`
/// when `target_path` is the authoritative in-place `expected_source` directory itself.
pub fn is_safe_owned_mount_path(
    paths: &PreenPaths,
    target_path: &Path,
    expected_source: Option<&Path>,
    owned_by_ledger: bool,
) -> bool {
    let Ok(meta) = fs::symlink_metadata(target_path) else {
        return true;
    };
    if expected_source.is_some_and(|src| is_same_in_place_source_dir(target_path, src)) {
        return false;
    }
    if owned_by_ledger {
        return true;
    }
    if crate::platform::is_link_or_junction(&meta) {
        let store_canon =
            fs::canonicalize(paths.skills_store_dir()).unwrap_or_else(|_| paths.skills_store_dir());
        let legacy_canon = fs::canonicalize(paths.legacy_skills_store_dir())
            .unwrap_or_else(|_| paths.legacy_skills_store_dir());
        let expected_canon = expected_source.and_then(|s| fs::canonicalize(s).ok());
        if let Some((raw_resolved, canon_opt)) = resolve_symlink_target_path(target_path) {
            if let Some(canon) = canon_opt {
                if expected_canon.as_deref() == Some(canon.as_path()) {
                    return true;
                }
                if canon.starts_with(&legacy_canon)
                    || (expected_source.is_none() && canon.starts_with(&store_canon))
                {
                    return true;
                }
            } else if raw_resolved.starts_with(paths.skills_store_dir())
                || raw_resolved.starts_with(&store_canon)
                || raw_resolved.starts_with(paths.legacy_skills_store_dir())
                || raw_resolved.starts_with(&legacy_canon)
            {
                // Dangling symlink that clearly points into Preen's managed store
                return true;
            }
        }
    }
    false
}

fn record_target_mount(
    skill_mounts: &mut SkillMountLedger,
    legacy_managed_skills: &mut BTreeMap<AgentId, BTreeSet<String>>,
    target: SkillTarget,
    skill_id: &str,
    record: ManagedMountRecord,
) {
    let key = target_ledger_key(target);
    skill_mounts
        .entry(key)
        .or_default()
        .insert(skill_id.to_string(), record);
    if let SkillTarget::Agent(agent) = target {
        legacy_managed_skills
            .entry(agent)
            .or_default()
            .insert(skill_id.to_string());
    }
}

fn unrecord_target_mount(
    skill_mounts: &mut SkillMountLedger,
    legacy_managed_skills: &mut BTreeMap<AgentId, BTreeSet<String>>,
    target: SkillTarget,
    skill_id: &str,
) {
    let key = target_ledger_key(target);
    if let Some(map) = skill_mounts.get_mut(&key) {
        map.remove(skill_id);
        if map.is_empty() {
            skill_mounts.remove(&key);
        }
    }
    if let SkillTarget::Agent(agent) = target
        && let Some(set) = legacy_managed_skills.get_mut(&agent)
    {
        set.remove(skill_id);
    }
}

/// Immediately enables or disables a managed Skill on either `SkillTarget::Universal`
/// (`~/.agents/skills`) or a specific `SkillTarget::Agent(AgentId)`, enforcing strict
/// non-destructive ownership checks and recording `ManagedMountRecord` metadata for drift tracking.
#[allow(clippy::too_many_arguments)]
pub fn set_skill_target_enabled(
    paths: &PreenPaths,
    managed_skills: &mut BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
    skill_mounts: &mut SkillMountLedger,
    legacy_managed_skills: &mut BTreeMap<AgentId, BTreeSet<String>>,
    policy: MountPolicy,
    skill_id: &str,
    target: SkillTarget,
    enabled: bool,
) -> Result<Option<AppliedMountKind>> {
    validate_safe_slug(skill_id)?;

    if let SkillTarget::Agent(agent) = target
        && !agent.supports_skills()
    {
        bail!(
            "客户端 `{}` 不支持本地 Skills 目录挂载",
            agent.display_name()
        );
    }

    let Some(target_root) = target_skills_dir(paths, target) else {
        bail!(
            "目标 `{}` 未配置本地 Skills 目录",
            target_ledger_key(target)
        );
    };
    let entry_snapshot = managed_skills
        .get(skill_id)
        .cloned()
        .with_context(|| format!("未找到已纳管的技能 `{skill_id}`"))?;

    let source_dir = resolve_skill_entry_dir(paths, skill_id, &entry_snapshot, custom_sources);
    let target_path = target_root.join(skill_id);
    // Strict ownership: rely on ledger ownership only (never treat an un-owned standalone dir or
    // in-place authoritative source dir as destructively removable just because config lists target).
    let ledger_owned = is_owned_in_ledger(skill_mounts, legacy_managed_skills, target, skill_id);
    let is_in_place_source = is_same_in_place_source_dir(&target_path, &source_dir);

    if enabled {
        if find_skill_markdown_file(&source_dir).is_none() {
            bail!(
                "技能 `{skill_id}` 的源目录缺少 SKILL.md：{}",
                source_dir.display()
            );
        }

        let parked_dir = paths.parked_skills_store_dir().join(skill_id);
        if target == SkillTarget::Universal
            && is_relocatable_store_skill(&entry_snapshot)
            && source_dir == parked_dir
            && fs::symlink_metadata(&target_path).is_err()
        {
            relocate_directory_atomically(&parked_dir, &target_path)?;
            let new_canon = fs::canonicalize(&target_path).unwrap_or_else(|_| target_path.clone());
            let new_hash = compute_skill_content_hash(&new_canon)?;
            if let Some(entry) = managed_skills.get_mut(skill_id) {
                entry.universal = true;
            }
            for &ag in &entry_snapshot.agents {
                if let Some(ag_root) = target_skills_dir(paths, SkillTarget::Agent(ag)) {
                    let ag_target = ag_root.join(skill_id);
                    if let Ok(mk) =
                        mount_skill_directory(&new_canon, &ag_target, skill_id, policy, true)
                    {
                        record_target_mount(
                            skill_mounts,
                            legacy_managed_skills,
                            SkillTarget::Agent(ag),
                            skill_id,
                            ManagedMountRecord {
                                mount_kind: mk,
                                source_dir: new_canon.clone(),
                                content_hash: new_hash.clone(),
                                updated_at: Utc::now(),
                            },
                        );
                    }
                }
            }
            return Ok(None);
        }

        // If the target path IS the authoritative in-place source directory itself (e.g. adopted
        // from `~/.agents/skills/<id>`), never mount onto itself or record it as a removable copy.
        if is_in_place_source {
            if let Some(entry) = managed_skills.get_mut(skill_id) {
                match target {
                    SkillTarget::Universal => entry.universal = true,
                    SkillTarget::Agent(agent) => {
                        entry.agents.insert(agent);
                    }
                }
            }
            return Ok(None);
        }

        // Prevent clobbering an external unmanaged symlink or standalone directory
        if fs::symlink_metadata(&target_path).is_ok()
            && !is_safe_owned_mount_path(paths, &target_path, Some(&source_dir), ledger_owned)
        {
            bail!(
                "目标路径已存在外部未纳管技能（为保护现有文件未覆盖）：{}",
                target_path.display()
            );
        }

        let canonical_source = fs::canonicalize(&source_dir).unwrap_or_else(|_| source_dir.clone());
        let content_hash = compute_skill_content_hash(&canonical_source)?;
        let effective_owned = ledger_owned
            || is_safe_owned_mount_path(paths, &target_path, Some(&canonical_source), false);
        let mount_kind = mount_skill_directory(
            &canonical_source,
            &target_path,
            skill_id,
            policy,
            effective_owned,
        )?;

        record_target_mount(
            skill_mounts,
            legacy_managed_skills,
            target,
            skill_id,
            ManagedMountRecord {
                mount_kind,
                source_dir: canonical_source,
                content_hash,
                updated_at: Utc::now(),
            },
        );
        if let Some(entry) = managed_skills.get_mut(skill_id) {
            match target {
                SkillTarget::Universal => entry.universal = true,
                SkillTarget::Agent(agent) => {
                    entry.agents.insert(agent);
                }
            }
        }
        Ok(Some(mount_kind))
    } else {
        if target == SkillTarget::Universal
            && is_in_place_source
            && is_relocatable_store_skill(&entry_snapshot)
            && paths.skills_store_dir() == paths.universal_skills_dir()
        {
            let parked_dir = paths.parked_skills_store_dir().join(skill_id);
            if fs::symlink_metadata(&parked_dir).is_ok() {
                let _ = remove_entry_no_follow(&parked_dir);
            }
            relocate_directory_atomically(&target_path, &parked_dir)?;
            let parked_canon = fs::canonicalize(&parked_dir).unwrap_or_else(|_| parked_dir.clone());
            let parked_hash = compute_skill_content_hash(&parked_canon)?;
            for &ag in &entry_snapshot.agents {
                if let Some(ag_root) = target_skills_dir(paths, SkillTarget::Agent(ag)) {
                    let ag_target = ag_root.join(skill_id);
                    if let Ok(mk) =
                        mount_skill_directory(&parked_canon, &ag_target, skill_id, policy, true)
                    {
                        record_target_mount(
                            skill_mounts,
                            legacy_managed_skills,
                            SkillTarget::Agent(ag),
                            skill_id,
                            ManagedMountRecord {
                                mount_kind: mk,
                                source_dir: parked_canon.clone(),
                                content_hash: parked_hash.clone(),
                                updated_at: Utc::now(),
                            },
                        );
                    }
                }
            }
        } else if !is_in_place_source
            && fs::symlink_metadata(&target_path).is_ok()
            && is_safe_owned_mount_path(paths, &target_path, Some(&source_dir), ledger_owned)
        {
            unmount_skill_directory(&target_path, skill_id, true)?;
        }
        unrecord_target_mount(skill_mounts, legacy_managed_skills, target, skill_id);
        if let Some(entry) = managed_skills.get_mut(skill_id) {
            match target {
                SkillTarget::Universal => entry.universal = false,
                SkillTarget::Agent(agent) => {
                    entry.agents.remove(&agent);
                }
            }
        }
        Ok(None)
    }
}

/// Non-destructively adopts an external Skill directory under Preen management.
/// - `AdoptMode::LinkInPlace`: registers the existing directory (preferring `SkillSource::ExternalDir`
///   if inside a configured source dir or `~/.agents/skills`, else `SkillSource::Local` pointing live
///   to its canonical path) with zero copying or deletion, attributing existing matching mounts.
/// - `AdoptMode::CopyToStore`: copies into Preen's central `skills/<id>` store; if `relink_target`
///   is specified and holds a standalone directory, backs it up to `backups/skills/` BEFORE replacing
///   it with a managed mount (eliminating split-brain drift and data loss).
#[allow(clippy::too_many_arguments)]
pub fn adopt_external_skill(
    paths: &PreenPaths,
    managed_skills: &mut BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
    skill_mounts: &mut SkillMountLedger,
    legacy_managed_skills: &mut BTreeMap<AgentId, BTreeSet<String>>,
    policy: MountPolicy,
    source_dir: &Path,
    explicit_id: Option<&str>,
    mode: AdoptMode,
    relink_target: Option<SkillTarget>,
) -> Result<AdoptSkillResult> {
    let parsed = validate_skill_dir(source_dir)?;
    let derived_id = explicit_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            source_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(slugify_skill_id)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            parsed
                .name
                .as_deref()
                .map(slugify_skill_id)
                .filter(|s| !s.is_empty())
        })
        .context("无法从目录名称或 SKILL.md 推导合法的技能 ID")?;
    validate_safe_slug(&derived_id)?;

    if managed_skills.contains_key(&derived_id) {
        bail!("技能 `{derived_id}` 已在 Preen 中纳管，请指定其他 ID 或直接管理现有条目");
    }

    match mode {
        AdoptMode::LinkInPlace => {
            let canon_source =
                fs::canonicalize(source_dir).unwrap_or_else(|_| source_dir.to_path_buf());
            let source_hash = compute_skill_content_hash(&canon_source)?;
            let skill_source = derive_external_skill_source(paths, &canon_source, custom_sources);

            let mut entry = SkillEntry {
                source: skill_source,
                agents: BTreeSet::new(),
                universal: false,
                tags: parsed.tags,
                description: parsed.summary.or(parsed.description),
            };

            let mut adopted_targets = Vec::new();
            let candidate_targets = all_skill_targets();
            for target in candidate_targets {
                if let SkillTarget::Agent(agent) = target
                    && !adapter_for(agent).is_detected(paths)
                {
                    continue;
                }
                let Some(dir) = target_skills_dir(paths, target) else {
                    continue;
                };
                let candidate_path = dir.join(&derived_id);
                let Ok(sym_meta) = fs::symlink_metadata(&candidate_path) else {
                    continue;
                };
                let is_symlink = is_link_or_junction(&sym_meta);
                let cand_canon = fs::canonicalize(&candidate_path).ok();
                let same_canon = cand_canon.as_deref() == Some(canon_source.as_path());
                let same_hash = !same_canon
                    && find_skill_markdown_file(&candidate_path).is_some()
                    && compute_skill_content_hash(&candidate_path).ok().as_deref()
                        == Some(source_hash.as_str());

                if same_canon || same_hash {
                    match target {
                        SkillTarget::Universal => entry.universal = true,
                        SkillTarget::Agent(agent) => {
                            entry.agents.insert(agent);
                        }
                    }
                    adopted_targets.push(target);

                    // Record mount in ledger only if it is already a symlink to the same canonical
                    // backing dir; leave standalone external copies un-owned so disabling won't delete them.
                    if is_symlink && same_canon {
                        record_target_mount(
                            skill_mounts,
                            legacy_managed_skills,
                            target,
                            &derived_id,
                            ManagedMountRecord {
                                mount_kind: AppliedMountKind::Symlink,
                                source_dir: canon_source.clone(),
                                content_hash: source_hash.clone(),
                                updated_at: Utc::now(),
                            },
                        );
                    }
                }
            }

            managed_skills.insert(derived_id.clone(), entry.clone());
            Ok(AdoptSkillResult {
                skill_id: derived_id,
                entry,
                backup_path: None,
                adopted_targets,
            })
        }
        AdoptMode::CopyToStore => {
            let (imported_id, mut entry) =
                import_local_skill_dir(paths, source_dir, Some(&derived_id), Vec::new())?;
            let stored_dir = paths.skills_store_dir().join(&imported_id);
            let stored_canon = fs::canonicalize(&stored_dir).unwrap_or_else(|_| stored_dir.clone());
            let stored_hash = compute_skill_content_hash(&stored_canon)?;

            let mut backup_path = None;
            let mut adopted_targets = Vec::new();

            if let Some(target) = relink_target
                && let Some(target_root) = target_skills_dir(paths, target)
            {
                let target_path = target_root.join(&imported_id);
                if let Ok(meta) = fs::symlink_metadata(&target_path)
                    && !is_link_or_junction(&meta)
                    && meta.is_dir()
                {
                    let bak = backup_skill_dir(
                        paths,
                        &target_ledger_key(target),
                        &imported_id,
                        &target_path,
                    )?;
                    backup_path = Some(bak);
                }
                let mount_kind =
                    mount_skill_directory(&stored_canon, &target_path, &imported_id, policy, true)?;
                record_target_mount(
                    skill_mounts,
                    legacy_managed_skills,
                    target,
                    &imported_id,
                    ManagedMountRecord {
                        mount_kind,
                        source_dir: stored_canon,
                        content_hash: stored_hash,
                        updated_at: Utc::now(),
                    },
                );
                match target {
                    SkillTarget::Universal => entry.universal = true,
                    SkillTarget::Agent(agent) => {
                        entry.agents.insert(agent);
                    }
                }
                adopted_targets.push(target);
            }

            managed_skills.insert(imported_id.clone(), entry.clone());
            Ok(AdoptSkillResult {
                skill_id: imported_id,
                entry,
                backup_path,
                adopted_targets,
            })
        }
    }
}

fn derive_external_skill_source(
    paths: &PreenPaths,
    canon_source: &Path,
    custom_sources: &[SkillSourceDirConfig],
) -> SkillSource {
    for src in custom_sources {
        let base = expand_tilde(&src.path, &paths.home_dir);
        let base_canon = fs::canonicalize(&base).unwrap_or(base);
        if let Ok(rel) = canon_source.strip_prefix(&base_canon) {
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            return SkillSource::ExternalDir {
                source_id: src.id.clone(),
                rel_path: if rel_str.is_empty() {
                    ".".to_string()
                } else {
                    rel_str
                },
            };
        }
    }

    let univ = paths.universal_skills_dir();
    let univ_canon = fs::canonicalize(&univ).unwrap_or(univ);
    if let Ok(rel) = canon_source.strip_prefix(&univ_canon) {
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !rel_str.is_empty() {
            return SkillSource::ExternalDir {
                source_id: "universal".to_string(),
                rel_path: rel_str,
            };
        }
    }

    SkillSource::Local {
        path: paths.shorten_home(canon_source),
    }
}

fn all_skill_targets() -> Vec<SkillTarget> {
    let mut out = Vec::with_capacity(1 + AgentId::ALL.len());
    out.push(SkillTarget::Universal);
    for agent in AgentId::ALL {
        if agent.supports_skills() {
            out.push(SkillTarget::Agent(agent));
        }
    }
    out
}

/// Detects mount drift across all managed Skills, Universal (`~/.agents/skills`), and all
/// skill-capable Agent directories, including missing mounts, broken symlinks, stale `Copy`
/// mounts, externally retargeted symlinks, unmanaged collisions, orphan mounts, and universal
/// inheritance.
pub fn detect_skill_drift(
    paths: &PreenPaths,
    managed_skills: &BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
    skill_mounts: &SkillMountLedger,
    legacy_managed_skills: &BTreeMap<AgentId, BTreeSet<String>>,
) -> SkillDriftReport {
    let mut report = SkillDriftReport::default();
    let mut inspected_pairs: BTreeSet<(String, String)> = BTreeSet::new();

    for (skill_id, entry) in managed_skills {
        let source_dir = resolve_skill_entry_dir(paths, skill_id, entry, custom_sources);
        let source_canon = fs::canonicalize(&source_dir).ok();
        let source_hash = source_canon
            .as_deref()
            .and_then(|d| compute_skill_content_hash(d).ok());

        // 1. Check Universal target (~/.agents/skills/<id>) if enabled
        let mut universal_healthy = false;
        if entry.universal {
            let target = SkillTarget::Universal;
            let key = target_ledger_key(target);
            inspected_pairs.insert((key, skill_id.clone()));
            let target_path = paths.universal_skills_dir().join(skill_id);
            let owned = is_owned_in_ledger(skill_mounts, legacy_managed_skills, target, skill_id);
            let item = inspect_target_mount_status(
                skill_id,
                target,
                &target_path,
                &source_dir,
                source_canon.as_deref(),
                source_hash.as_deref(),
                owned,
            );
            universal_healthy = item.status == MountDriftStatus::Synced;
            push_drift_entry(&mut report, item);
        }

        // 2. Check every skill-capable Agent
        for agent in AgentId::ALL {
            if !agent.supports_skills() {
                continue;
            }
            let Some(agent_skills_dir) = adapter_for(agent).skills_dir(paths) else {
                continue;
            };
            let target = SkillTarget::Agent(agent);
            let target_path = agent_skills_dir.join(skill_id);

            if entry.agents.contains(&agent) {
                let key = target_ledger_key(target);
                inspected_pairs.insert((key, skill_id.clone()));
                let owned =
                    is_owned_in_ledger(skill_mounts, legacy_managed_skills, target, skill_id);
                let item = inspect_target_mount_status(
                    skill_id,
                    target,
                    &target_path,
                    &source_dir,
                    source_canon.as_deref(),
                    source_hash.as_deref(),
                    owned,
                );
                push_drift_entry(&mut report, item);
            } else if entry.universal && agent.supports_universal_skills() && universal_healthy {
                push_drift_entry(
                    &mut report,
                    SkillDriftEntry {
                        skill_id: skill_id.clone(),
                        target,
                        target_path: paths.universal_skills_dir().join(skill_id),
                        status: MountDriftStatus::InheritedViaUniversal,
                        expected_source: source_canon.clone().or_else(|| Some(source_dir.clone())),
                        actual_target: Some(paths.universal_skills_dir().join(skill_id)),
                        detail: "通过 ~/.agents/skills 通用目录自动继承生效".to_string(),
                    },
                );
            }
        }
    }

    // 3. Detect orphan mounts recorded in ledger (v2 & v1) that are no longer enabled
    for (target_key, mounts) in skill_mounts {
        let Some(target) = parse_target_ledger_key(target_key) else {
            continue;
        };
        let Some(dir) = target_skills_dir(paths, target) else {
            continue;
        };
        for skill_id in mounts.keys() {
            if inspected_pairs.contains(&(target_key.clone(), skill_id.clone())) {
                continue;
            }
            inspected_pairs.insert((target_key.clone(), skill_id.clone()));
            let target_path = dir.join(skill_id);
            if fs::symlink_metadata(&target_path).is_ok() {
                push_drift_entry(
                    &mut report,
                    SkillDriftEntry {
                        skill_id: skill_id.clone(),
                        target,
                        target_path,
                        status: MountDriftStatus::OrphanMount,
                        expected_source: None,
                        actual_target: None,
                        detail: "账本记录的孤立挂载（已从配置停用或移除）".to_string(),
                    },
                );
            }
        }
    }

    for (&agent, skill_ids) in legacy_managed_skills {
        let target = SkillTarget::Agent(agent);
        let target_key = target_ledger_key(target);
        let Some(dir) = target_skills_dir(paths, target) else {
            continue;
        };
        for skill_id in skill_ids {
            if inspected_pairs.contains(&(target_key.clone(), skill_id.clone())) {
                continue;
            }
            inspected_pairs.insert((target_key.clone(), skill_id.clone()));
            let target_path = dir.join(skill_id);
            if fs::symlink_metadata(&target_path).is_ok() {
                push_drift_entry(
                    &mut report,
                    SkillDriftEntry {
                        skill_id: skill_id.clone(),
                        target,
                        target_path,
                        status: MountDriftStatus::OrphanMount,
                        expected_source: None,
                        actual_target: None,
                        detail: "旧版账本记录的孤立挂载（已从配置停用或移除）".to_string(),
                    },
                );
            }
        }
    }

    // 4. Detect unmarked symlinks pointing directly into Preen's store for removed/disabled skills
    let store_canon =
        fs::canonicalize(paths.skills_store_dir()).unwrap_or_else(|_| paths.skills_store_dir());
    let legacy_canon = fs::canonicalize(paths.legacy_skills_store_dir())
        .unwrap_or_else(|_| paths.legacy_skills_store_dir());
    for target in all_skill_targets() {
        if target == SkillTarget::Universal {
            continue;
        }
        let target_key = target_ledger_key(target);
        let Some(dir) = target_skills_dir(paths, target) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.')
                || inspected_pairs.contains(&(target_key.clone(), name.to_string()))
            {
                continue;
            }
            let Ok(sym_meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !crate::platform::is_link_or_junction(&sym_meta) {
                continue;
            }
            if let Some((raw_resolved, canon_opt)) = resolve_symlink_target_path(&path) {
                let points_into_legacy = canon_opt
                    .as_deref()
                    .is_some_and(|c| c.starts_with(&legacy_canon))
                    || raw_resolved.starts_with(paths.legacy_skills_store_dir())
                    || raw_resolved.starts_with(&legacy_canon);
                let points_into_primary = canon_opt
                    .as_deref()
                    .is_some_and(|c| c.starts_with(&store_canon))
                    || raw_resolved.starts_with(paths.skills_store_dir())
                    || raw_resolved.starts_with(&store_canon);
                // Because `~/.agents/skills` may also hold user-created external unmanaged skills,
                // only classify an unmarked symlink into `~/.agents/skills/<name>` as an orphan
                // when `<name>` is a Preen-managed skill (disabled on this target) or a broken link.
                let is_orphan_store_link = points_into_legacy
                    || (points_into_primary
                        && (managed_skills.contains_key(name) || canon_opt.is_none()));
                if is_orphan_store_link {
                    inspected_pairs.insert((target_key.clone(), name.to_string()));
                    push_drift_entry(
                        &mut report,
                        SkillDriftEntry {
                            skill_id: name.to_string(),
                            target,
                            target_path: path,
                            status: MountDriftStatus::OrphanMount,
                            expected_source: None,
                            actual_target: canon_opt.or(Some(raw_resolved)),
                            detail: "指向 Preen 技能目录的孤立符号链接（未在 preen.toml 中启用）"
                                .to_string(),
                        },
                    );
                }
            }
        }
    }

    report
}

fn inspect_target_mount_status(
    skill_id: &str,
    target: SkillTarget,
    target_path: &Path,
    source_dir: &Path,
    source_canon: Option<&Path>,
    source_hash: Option<&str>,
    owned_by_ledger: bool,
) -> SkillDriftEntry {
    let expected_source = source_canon
        .map(Path::to_path_buf)
        .or_else(|| Some(source_dir.to_path_buf()));

    let Ok(sym_meta) = fs::symlink_metadata(target_path) else {
        return SkillDriftEntry {
            skill_id: skill_id.to_string(),
            target,
            target_path: target_path.to_path_buf(),
            status: MountDriftStatus::Missing,
            expected_source,
            actual_target: None,
            detail: "配置已启用，但目标目录中缺少挂载项".to_string(),
        };
    };

    if is_link_or_junction(&sym_meta) {
        let Some((raw_resolved, canon_opt)) = resolve_symlink_target_path(target_path) else {
            return SkillDriftEntry {
                skill_id: skill_id.to_string(),
                target,
                target_path: target_path.to_path_buf(),
                status: MountDriftStatus::BrokenSymlink,
                expected_source,
                actual_target: None,
                detail: "符号链接无法读取或已损坏".to_string(),
            };
        };

        let Some(actual_canon) = canon_opt else {
            return SkillDriftEntry {
                skill_id: skill_id.to_string(),
                target,
                target_path: target_path.to_path_buf(),
                status: MountDriftStatus::BrokenSymlink,
                expected_source,
                actual_target: Some(raw_resolved),
                detail: "符号链接指向的源目录已不存在（悬空软链）".to_string(),
            };
        };

        if source_canon.is_some_and(|exp| exp == actual_canon.as_path()) {
            return SkillDriftEntry {
                skill_id: skill_id.to_string(),
                target,
                target_path: target_path.to_path_buf(),
                status: MountDriftStatus::Synced,
                expected_source,
                actual_target: Some(actual_canon),
                detail: "符号链接已同步".to_string(),
            };
        }

        return SkillDriftEntry {
            skill_id: skill_id.to_string(),
            target,
            target_path: target_path.to_path_buf(),
            status: MountDriftStatus::Retargeted,
            expected_source,
            actual_target: Some(actual_canon),
            detail: "符号链接指向了不同的技能目录".to_string(),
        };
    }

    // Non-symlink directory on disk (in-place source dir, Preen CopyOnly mount, or unmanaged collision)
    if sym_meta.is_dir() {
        let target_canon = fs::canonicalize(target_path).ok();
        if source_canon.is_some() && target_canon.as_deref() == source_canon {
            return SkillDriftEntry {
                skill_id: skill_id.to_string(),
                target,
                target_path: target_path.to_path_buf(),
                status: MountDriftStatus::Synced,
                expected_source,
                actual_target: target_canon.or_else(|| Some(target_path.to_path_buf())),
                detail: "原位纳管源目录已就绪".to_string(),
            };
        }

        let target_hash = compute_skill_content_hash(target_path).ok();
        let hash_matches = source_hash.is_some() && target_hash.as_deref() == source_hash;

        if owned_by_ledger {
            if hash_matches {
                return SkillDriftEntry {
                    skill_id: skill_id.to_string(),
                    target,
                    target_path: target_path.to_path_buf(),
                    status: MountDriftStatus::Synced,
                    expected_source,
                    actual_target: Some(target_path.to_path_buf()),
                    detail: "复制副本内容与源目录一致".to_string(),
                };
            }
            return SkillDriftEntry {
                skill_id: skill_id.to_string(),
                target,
                target_path: target_path.to_path_buf(),
                status: MountDriftStatus::StaleCopy,
                expected_source,
                actual_target: Some(target_path.to_path_buf()),
                detail: "复制副本已落后于源目录内容，需要重新同步".to_string(),
            };
        }

        return SkillDriftEntry {
            skill_id: skill_id.to_string(),
            target,
            target_path: target_path.to_path_buf(),
            status: MountDriftStatus::UnmanagedCollision,
            expected_source,
            actual_target: Some(target_path.to_path_buf()),
            detail: if hash_matches {
                "目标路径存在同内容的外部独立目录（未登记为 Preen 托管）".to_string()
            } else {
                "目标路径存在不同内容的外部独立目录（已保护，未自动覆盖）".to_string()
            },
        };
    }

    SkillDriftEntry {
        skill_id: skill_id.to_string(),
        target,
        target_path: target_path.to_path_buf(),
        status: MountDriftStatus::UnmanagedCollision,
        expected_source,
        actual_target: Some(target_path.to_path_buf()),
        detail: "目标路径被外部非目录文件占用".to_string(),
    }
}

fn push_drift_entry(report: &mut SkillDriftReport, entry: SkillDriftEntry) {
    match entry.status {
        MountDriftStatus::Synced => report.synced_count += 1,
        MountDriftStatus::InheritedViaUniversal => report.inherited_count += 1,
        _ => report.drifted_count += 1,
    }
    report.items.push(entry);
}

/// Checks whether an `UnmanagedCollision` directory at `target_path` has the exact same SHA-256
/// content hash as Preen's resolved source directory for `skill_id`. When identical, returns
/// `Some((canonical_source_dir, content_hash))` so Preen can non-destructively adopt and mount it.
pub fn is_identical_skill_dir_collision(
    paths: &PreenPaths,
    managed_skills: &BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
    skill_id: &str,
    target_path: &Path,
) -> Option<(PathBuf, String)> {
    let entry = managed_skills.get(skill_id)?;
    let meta = fs::symlink_metadata(target_path).ok()?;
    if is_link_or_junction(&meta) || !meta.is_dir() {
        return None;
    }
    let source_dir = resolve_skill_entry_dir(paths, skill_id, entry, custom_sources);
    let canon_source = fs::canonicalize(&source_dir).unwrap_or(source_dir);
    let src_hash = compute_skill_content_hash(&canon_source).ok()?;
    let dst_hash = compute_skill_content_hash(target_path).ok()?;
    (src_hash == dst_hash).then_some((canon_source, src_hash))
}

/// Reconciles detected Skill mount drift safely (supports `dry_run` preview and optional single
/// `only_skill` scoping). Automatically adopts identical-content `UnmanagedCollision` directories
/// into Preen-managed mounts while preserving divergent unowned directories untouched.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_skill_drift(
    paths: &PreenPaths,
    managed_skills: &BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
    skill_mounts: &mut SkillMountLedger,
    legacy_managed_skills: &mut BTreeMap<AgentId, BTreeSet<String>>,
    policy: MountPolicy,
    only_skill: Option<&str>,
    dry_run: bool,
) -> Result<SkillReconcileReport> {
    reconcile_skill_drift_scoped(
        paths,
        managed_skills,
        custom_sources,
        skill_mounts,
        legacy_managed_skills,
        policy,
        only_skill,
        None,
        dry_run,
    )
}

/// Scoped variant of `reconcile_skill_drift` restricting disk mounts and orphan cleanup strictly
/// to `allowed_targets` (e.g. `SkillTarget::Universal` + currently detected `AgentId`s) so Quick
/// Sync never recreates directories or mounts for uninstalled clients.
#[allow(clippy::too_many_arguments)]
pub fn reconcile_skill_drift_scoped(
    paths: &PreenPaths,
    managed_skills: &BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
    skill_mounts: &mut SkillMountLedger,
    legacy_managed_skills: &mut BTreeMap<AgentId, BTreeSet<String>>,
    policy: MountPolicy,
    only_skill: Option<&str>,
    allowed_targets: Option<&BTreeSet<SkillTarget>>,
    dry_run: bool,
) -> Result<SkillReconcileReport> {
    let drift = detect_skill_drift(
        paths,
        managed_skills,
        custom_sources,
        skill_mounts,
        legacy_managed_skills,
    );

    let mut out = SkillReconcileReport {
        dry_run,
        ..Default::default()
    };

    for item in drift.drifted_items() {
        if only_skill.is_some_and(|filter| filter != item.skill_id) {
            continue;
        }
        if allowed_targets.is_some_and(|allowed| !allowed.contains(&item.target)) {
            continue;
        }
        let owned = is_owned_in_ledger(
            skill_mounts,
            legacy_managed_skills,
            item.target,
            &item.skill_id,
        );

        match item.status {
            MountDriftStatus::Missing
            | MountDriftStatus::BrokenSymlink
            | MountDriftStatus::StaleCopy => {
                let action_name = match item.status {
                    MountDriftStatus::Missing => "mount",
                    MountDriftStatus::BrokenSymlink => "remount",
                    MountDriftStatus::StaleCopy => "resync_copy",
                    _ => "mount",
                };
                if dry_run {
                    out.actions.push(SkillReconcileAction {
                        skill_id: item.skill_id.clone(),
                        target: item.target,
                        target_path: item.target_path.clone(),
                        previous_status: item.status,
                        action: action_name.to_string(),
                        applied: false,
                        error: None,
                    });
                    continue;
                }
                let Some(entry) = managed_skills.get(&item.skill_id) else {
                    out.skipped_count += 1;
                    continue;
                };
                let source_dir =
                    resolve_skill_entry_dir(paths, &item.skill_id, entry, custom_sources);
                let canon_source = fs::canonicalize(&source_dir).unwrap_or(source_dir);
                if is_same_in_place_source_dir(&item.target_path, &canon_source) {
                    out.skipped_count += 1;
                    continue;
                }
                let res = compute_skill_content_hash(&canon_source).and_then(|hash| {
                    let kind = mount_skill_directory(
                        &canon_source,
                        &item.target_path,
                        &item.skill_id,
                        policy,
                        true,
                    )?;
                    Ok((kind, hash))
                });
                match res {
                    Ok((mount_kind, content_hash)) => {
                        record_target_mount(
                            skill_mounts,
                            legacy_managed_skills,
                            item.target,
                            &item.skill_id,
                            ManagedMountRecord {
                                mount_kind,
                                source_dir: canon_source,
                                content_hash,
                                updated_at: Utc::now(),
                            },
                        );
                        out.applied_count += 1;
                        out.actions.push(SkillReconcileAction {
                            skill_id: item.skill_id.clone(),
                            target: item.target,
                            target_path: item.target_path.clone(),
                            previous_status: item.status,
                            action: action_name.to_string(),
                            applied: true,
                            error: None,
                        });
                    }
                    Err(err) => {
                        out.error_count += 1;
                        out.actions.push(SkillReconcileAction {
                            skill_id: item.skill_id.clone(),
                            target: item.target,
                            target_path: item.target_path.clone(),
                            previous_status: item.status,
                            action: action_name.to_string(),
                            applied: false,
                            error: Some(err.to_string()),
                        });
                    }
                }
            }
            MountDriftStatus::Retargeted => {
                if !owned {
                    out.skipped_count += 1;
                    out.actions.push(SkillReconcileAction {
                        skill_id: item.skill_id.clone(),
                        target: item.target,
                        target_path: item.target_path.clone(),
                        previous_status: item.status,
                        action: "skip_collision".to_string(),
                        applied: false,
                        error: None,
                    });
                    continue;
                }
                if dry_run {
                    out.actions.push(SkillReconcileAction {
                        skill_id: item.skill_id.clone(),
                        target: item.target,
                        target_path: item.target_path.clone(),
                        previous_status: item.status,
                        action: "remount".to_string(),
                        applied: false,
                        error: None,
                    });
                    continue;
                }
                let Some(entry) = managed_skills.get(&item.skill_id) else {
                    out.skipped_count += 1;
                    continue;
                };
                let source_dir =
                    resolve_skill_entry_dir(paths, &item.skill_id, entry, custom_sources);
                let canon_source = fs::canonicalize(&source_dir).unwrap_or(source_dir);
                match compute_skill_content_hash(&canon_source).and_then(|hash| {
                    let kind = mount_skill_directory(
                        &canon_source,
                        &item.target_path,
                        &item.skill_id,
                        policy,
                        true,
                    )?;
                    Ok((kind, hash))
                }) {
                    Ok((mount_kind, content_hash)) => {
                        record_target_mount(
                            skill_mounts,
                            legacy_managed_skills,
                            item.target,
                            &item.skill_id,
                            ManagedMountRecord {
                                mount_kind,
                                source_dir: canon_source,
                                content_hash,
                                updated_at: Utc::now(),
                            },
                        );
                        out.applied_count += 1;
                        out.actions.push(SkillReconcileAction {
                            skill_id: item.skill_id.clone(),
                            target: item.target,
                            target_path: item.target_path.clone(),
                            previous_status: item.status,
                            action: "remount".to_string(),
                            applied: true,
                            error: None,
                        });
                    }
                    Err(err) => {
                        out.error_count += 1;
                        out.actions.push(SkillReconcileAction {
                            skill_id: item.skill_id.clone(),
                            target: item.target,
                            target_path: item.target_path.clone(),
                            previous_status: item.status,
                            action: "remount".to_string(),
                            applied: false,
                            error: Some(err.to_string()),
                        });
                    }
                }
            }
            MountDriftStatus::OrphanMount => {
                if dry_run {
                    out.actions.push(SkillReconcileAction {
                        skill_id: item.skill_id.clone(),
                        target: item.target,
                        target_path: item.target_path.clone(),
                        previous_status: item.status,
                        action: "remove_orphan".to_string(),
                        applied: false,
                        error: None,
                    });
                    continue;
                }
                let is_any_managed_source = managed_skills.iter().any(|(id, entry)| {
                    let src = resolve_skill_entry_dir(paths, id, entry, custom_sources);
                    is_same_in_place_source_dir(&item.target_path, &src)
                });
                if !is_any_managed_source
                    && is_safe_owned_mount_path(paths, &item.target_path, None, owned)
                {
                    match unmount_skill_directory(&item.target_path, &item.skill_id, true) {
                        Ok(_) => {
                            unrecord_target_mount(
                                skill_mounts,
                                legacy_managed_skills,
                                item.target,
                                &item.skill_id,
                            );
                            out.applied_count += 1;
                            out.actions.push(SkillReconcileAction {
                                skill_id: item.skill_id.clone(),
                                target: item.target,
                                target_path: item.target_path.clone(),
                                previous_status: item.status,
                                action: "remove_orphan".to_string(),
                                applied: true,
                                error: None,
                            });
                        }
                        Err(err) => {
                            out.error_count += 1;
                            out.actions.push(SkillReconcileAction {
                                skill_id: item.skill_id.clone(),
                                target: item.target,
                                target_path: item.target_path.clone(),
                                previous_status: item.status,
                                action: "remove_orphan".to_string(),
                                applied: false,
                                error: Some(err.to_string()),
                            });
                        }
                    }
                } else {
                    out.skipped_count += 1;
                    out.actions.push(SkillReconcileAction {
                        skill_id: item.skill_id.clone(),
                        target: item.target,
                        target_path: item.target_path.clone(),
                        previous_status: item.status,
                        action: "skip_collision".to_string(),
                        applied: false,
                        error: None,
                    });
                }
            }
            MountDriftStatus::UnmanagedCollision => {
                if let Some((canon_source, content_hash)) = is_identical_skill_dir_collision(
                    paths,
                    managed_skills,
                    custom_sources,
                    &item.skill_id,
                    &item.target_path,
                ) {
                    if dry_run {
                        out.actions.push(SkillReconcileAction {
                            skill_id: item.skill_id.clone(),
                            target: item.target,
                            target_path: item.target_path.clone(),
                            previous_status: item.status,
                            action: "adopt_identical_mount".to_string(),
                            applied: false,
                            error: None,
                        });
                        continue;
                    }
                    if is_same_in_place_source_dir(&item.target_path, &canon_source) {
                        record_target_mount(
                            skill_mounts,
                            legacy_managed_skills,
                            item.target,
                            &item.skill_id,
                            ManagedMountRecord {
                                mount_kind: AppliedMountKind::Copy,
                                source_dir: canon_source,
                                content_hash,
                                updated_at: Utc::now(),
                            },
                        );
                        out.applied_count += 1;
                        out.actions.push(SkillReconcileAction {
                            skill_id: item.skill_id.clone(),
                            target: item.target,
                            target_path: item.target_path.clone(),
                            previous_status: item.status,
                            action: "adopt_identical_mount".to_string(),
                            applied: true,
                            error: None,
                        });
                        continue;
                    }
                    match mount_skill_directory(
                        &canon_source,
                        &item.target_path,
                        &item.skill_id,
                        policy,
                        true,
                    ) {
                        Ok(mount_kind) => {
                            record_target_mount(
                                skill_mounts,
                                legacy_managed_skills,
                                item.target,
                                &item.skill_id,
                                ManagedMountRecord {
                                    mount_kind,
                                    source_dir: canon_source,
                                    content_hash,
                                    updated_at: Utc::now(),
                                },
                            );
                            out.applied_count += 1;
                            out.actions.push(SkillReconcileAction {
                                skill_id: item.skill_id.clone(),
                                target: item.target,
                                target_path: item.target_path.clone(),
                                previous_status: item.status,
                                action: "adopt_identical_mount".to_string(),
                                applied: true,
                                error: None,
                            });
                        }
                        Err(err) => {
                            out.error_count += 1;
                            out.actions.push(SkillReconcileAction {
                                skill_id: item.skill_id.clone(),
                                target: item.target,
                                target_path: item.target_path.clone(),
                                previous_status: item.status,
                                action: "adopt_identical_mount".to_string(),
                                applied: false,
                                error: Some(err.to_string()),
                            });
                        }
                    }
                } else {
                    out.skipped_count += 1;
                    out.actions.push(SkillReconcileAction {
                        skill_id: item.skill_id.clone(),
                        target: item.target,
                        target_path: item.target_path.clone(),
                        previous_status: item.status,
                        action: "skip_collision".to_string(),
                        applied: false,
                        error: None,
                    });
                }
            }
            MountDriftStatus::Synced | MountDriftStatus::InheritedViaUniversal => {}
        }
    }

    Ok(out)
}

/// Refreshes all copied (non-symlink) mounts of `skill_id` when its source files changed
/// (for example after a Git pull or local edit). Returns the count of refreshed targets.
#[allow(clippy::too_many_arguments)]
pub fn refresh_copied_mounts_for_skill(
    paths: &PreenPaths,
    managed_skills: &BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
    skill_mounts: &mut SkillMountLedger,
    legacy_managed_skills: &mut BTreeMap<AgentId, BTreeSet<String>>,
    policy: MountPolicy,
    skill_id: &str,
) -> Result<usize> {
    let Some(entry) = managed_skills.get(skill_id) else {
        return Ok(0);
    };
    let source_dir = resolve_skill_entry_dir(paths, skill_id, entry, custom_sources);
    let canon_source = fs::canonicalize(&source_dir).unwrap_or(source_dir);
    let current_hash = compute_skill_content_hash(&canon_source)?;

    let mut targets = Vec::new();
    if entry.universal {
        targets.push(SkillTarget::Universal);
    }
    for &agent in &entry.agents {
        if agent.supports_skills() {
            targets.push(SkillTarget::Agent(agent));
        }
    }

    let mut refreshed = 0usize;
    for target in targets {
        let Some(dir) = target_skills_dir(paths, target) else {
            continue;
        };
        let target_path = dir.join(skill_id);
        let is_symlink = fs::symlink_metadata(&target_path)
            .map(|m| is_link_or_junction(&m))
            .unwrap_or(false);
        if is_symlink || is_same_in_place_source_dir(&target_path, &canon_source) {
            continue;
        }
        let target_hash = compute_skill_content_hash(&target_path).ok();
        if target_hash.as_deref() == Some(current_hash.as_str()) {
            continue;
        }
        let owned = is_owned_in_ledger(skill_mounts, legacy_managed_skills, target, skill_id);
        if !owned {
            continue;
        }
        let mount_kind =
            mount_skill_directory(&canon_source, &target_path, skill_id, policy, true)?;
        record_target_mount(
            skill_mounts,
            legacy_managed_skills,
            target,
            skill_id,
            ManagedMountRecord {
                mount_kind,
                source_dir: canon_source.clone(),
                content_hash: current_hash.clone(),
                updated_at: Utc::now(),
            },
        );
        refreshed += 1;
    }

    Ok(refreshed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::SkillSourceDirKind;
    use crate::core::skill_store::create_new_skill;
    use tempfile::TempDir;

    #[test]
    fn universal_mount_marks_compatible_agents_inherited_and_copy_drift_reconciles() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        let (id, entry) = create_new_skill(
            &paths,
            "sync-demo",
            "Demo skill for drift checks",
            "# V1\nInitial body",
            vec!["test".into()],
        )
        .unwrap();
        let mut skills = BTreeMap::from([(id.clone(), entry)]);
        let mut mounts = SkillMountLedger::new();
        let mut legacy = BTreeMap::new();

        // 1. Enable on Universal (~/.agents/skills) with CopyOnly policy
        // 1. Enable on Universal (~/.agents/skills, in-place standard store) + CopyOnly mount on ClaudeCode
        set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::CopyOnly,
            &id,
            SkillTarget::Universal,
            true,
        )
        .unwrap();
        set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::CopyOnly,
            &id,
            SkillTarget::Agent(AgentId::ClaudeCode),
            true,
        )
        .unwrap();

        let drift_clean = detect_skill_drift(&paths, &skills, &[], &mounts, &legacy);
        assert_eq!(drift_clean.drifted_count, 0);
        assert_eq!(drift_clean.synced_count, 2);
        assert!(drift_clean.items.iter().any(|i| {
            i.target == SkillTarget::Agent(AgentId::Codex)
                && i.status == MountDriftStatus::InheritedViaUniversal
        }));
        assert!(drift_clean.items.iter().any(|i| {
            i.target == SkillTarget::Agent(AgentId::ClaudeCode)
                && i.status == MountDriftStatus::Synced
        }));

        // 2. Edit source SKILL.md in ~/.agents/skills -> ClaudeCode's CopyOnly mount becomes StaleCopy
        let store_md = paths.skills_store_dir().join(&id).join("SKILL.md");
        fs::write(
            &store_md,
            "---\nname: sync-demo\ndescription: Updated V2\n---\n# V2\nUpdated body\n",
        )
        .unwrap();

        let drift_stale = detect_skill_drift(&paths, &skills, &[], &mounts, &legacy);
        assert_eq!(drift_stale.drifted_count, 1);
        assert_eq!(
            drift_stale.drifted_items()[0].status,
            MountDriftStatus::StaleCopy
        );

        // 3. Dry-run reconcile reports action without modifying disk
        let dry = reconcile_skill_drift(
            &paths,
            &skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::CopyOnly,
            None,
            true,
        )
        .unwrap();
        assert_eq!(dry.actions.len(), 1);
        assert_eq!(dry.actions[0].action, "resync_copy");
        assert!(!dry.actions[0].applied);

        // 4. Real reconcile brings ClaudeCode copy back to Synced
        let applied = reconcile_skill_drift(
            &paths,
            &skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::CopyOnly,
            None,
            false,
        )
        .unwrap();
        assert_eq!(applied.applied_count, 1);
        let drift_after = detect_skill_drift(&paths, &skills, &[], &mounts, &legacy);
        assert_eq!(drift_after.drifted_count, 0);
        assert!(
            fs::read_to_string(
                paths
                    .home_dir
                    .join(".claude")
                    .join("skills")
                    .join(&id)
                    .join("SKILL.md")
            )
            .unwrap()
            .contains("Updated body")
        );
    }

    #[test]
    fn non_destructive_adopt_link_in_place_and_copy_with_backup() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // External hub skill ~/.skillshub/hub-tool
        let hub_root = paths.home_dir.join(".skillshub");
        let hub_skill = hub_root.join("hub-tool");
        fs::create_dir_all(&hub_skill).unwrap();
        fs::write(
            hub_skill.join("SKILL.md"),
            "---\nname: hub-tool\ndescription: Live hub skill\n---\n# Hub\n",
        )
        .unwrap();

        let custom_sources = vec![SkillSourceDirConfig {
            id: "skillshub".to_string(),
            label: "Skillshub".to_string(),
            path: "~/.skillshub".to_string(),
            kind: SkillSourceDirKind::Directory,
            enabled: true,
            recursive: true,
            max_depth: 3,
        }];

        let mut skills = BTreeMap::new();
        let mut mounts = SkillMountLedger::new();
        let mut legacy = BTreeMap::new();

        let res = adopt_external_skill(
            &paths,
            &mut skills,
            &custom_sources,
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            &hub_skill,
            None,
            AdoptMode::LinkInPlace,
            None,
        )
        .unwrap();
        assert_eq!(res.skill_id, "hub-tool");
        assert_eq!(
            res.entry.source,
            SkillSource::ExternalDir {
                source_id: "skillshub".to_string(),
                rel_path: "hub-tool".to_string(),
            }
        );

        // Standalone agent skill adopted via CopyToStore creates backup before relinking
        let claude_skill = paths
            .home_dir
            .join(".claude")
            .join("skills")
            .join("solo-skill");
        fs::create_dir_all(&claude_skill).unwrap();
        fs::write(
            claude_skill.join("SKILL.md"),
            "---\nname: solo-skill\ndescription: Standalone Claude skill\n---\n# Solo\n",
        )
        .unwrap();

        let copied = adopt_external_skill(
            &paths,
            &mut skills,
            &custom_sources,
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            &claude_skill,
            None,
            AdoptMode::CopyToStore,
            Some(SkillTarget::Agent(AgentId::ClaudeCode)),
        )
        .unwrap();
        assert_eq!(copied.skill_id, "solo-skill");
        assert!(
            copied
                .backup_path
                .as_ref()
                .is_some_and(|p| p.join("SKILL.md").is_file())
        );
        assert!(copied.entry.agents.contains(&AgentId::ClaudeCode));
    }

    #[test]
    fn refuses_to_clobber_unmanaged_directory_or_symlink_collision() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        let (id, entry) = create_new_skill(
            &paths,
            "guarded-skill",
            "Managed version",
            "# Managed\n",
            vec![],
        )
        .unwrap();
        let mut skills = BTreeMap::from([(id.clone(), entry)]);
        let mut mounts = SkillMountLedger::new();
        let mut legacy = BTreeMap::new();

        // Pre-existing unmanaged dir in ~/.claude/skills/guarded-skill
        let unmanaged = paths.home_dir.join(".claude").join("skills").join(&id);
        fs::create_dir_all(&unmanaged).unwrap();
        fs::write(unmanaged.join("SKILL.md"), "# User handwritten\n").unwrap();

        let err = set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            &id,
            SkillTarget::Agent(AgentId::ClaudeCode),
            true,
        );
        assert!(err.is_err());
        assert!(
            fs::read_to_string(unmanaged.join("SKILL.md"))
                .unwrap()
                .contains("User handwritten")
        );
    }

    #[test]
    fn in_place_adopt_never_deletes_or_self_symlinks_source_and_reports_synced_drift() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Seed an external skill directly inside ~/.agents/skills/shared-guide
        let shared_dir = paths.universal_skills_dir().join("shared-guide");
        fs::create_dir_all(shared_dir.join("scripts")).unwrap();
        fs::write(
            shared_dir.join("SKILL.md"),
            "---\nname: shared-guide\ndescription: Shared universal guide\n---\n# Guide\n",
        )
        .unwrap();
        fs::write(shared_dir.join("scripts/run.sh"), "#!/bin/sh\necho ok\n").unwrap();

        // Also seed an identical standalone external copy in ~/.codex/skills/shared-guide
        let codex_copy = paths
            .home_dir
            .join(".codex")
            .join("skills")
            .join("shared-guide");
        copy_dir_recursive(&shared_dir, &codex_copy).unwrap();

        let mut skills = BTreeMap::new();
        let mut mounts = SkillMountLedger::new();
        let mut legacy = BTreeMap::new();

        // 1. Adopt in-place
        let adopted = adopt_external_skill(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            &shared_dir,
            None,
            AdoptMode::LinkInPlace,
            None,
        )
        .unwrap();
        assert_eq!(adopted.skill_id, "shared-guide");
        assert!(adopted.entry.universal);
        assert!(adopted.entry.agents.contains(&AgentId::Codex));

        // 2. Immediately check drift -> Universal source dir MUST be Synced (NOT UnmanagedCollision!)
        let drift = detect_skill_drift(&paths, &skills, &[], &mounts, &legacy);
        let univ_item = drift
            .items
            .iter()
            .find(|i| i.skill_id == "shared-guide" && i.target == SkillTarget::Universal)
            .expect("universal drift item");
        assert_eq!(univ_item.status, MountDriftStatus::Synced);

        // 3. Re-enabling Universal must be a safe no-op (must NOT delete source or create self-symlink)
        let re_enable = set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            "shared-guide",
            SkillTarget::Universal,
            true,
        )
        .unwrap();
        assert_eq!(re_enable, None);
        assert!(
            !fs::symlink_metadata(&shared_dir)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(shared_dir.join("SKILL.md").is_file());
        assert!(shared_dir.join("scripts/run.sh").is_file());

        // 4. Enable on Claude Code -> mounts cleanly without touching ~/.agents/skills/shared-guide
        set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            "shared-guide",
            SkillTarget::Agent(AgentId::ClaudeCode),
            true,
        )
        .unwrap();
        let claude_mount = paths
            .home_dir
            .join(".claude")
            .join("skills")
            .join("shared-guide");
        assert!(claude_mount.join("SKILL.md").is_file());

        // 5. Disable Universal -> updates config only, NEVER deletes authoritative source dir!
        set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            "shared-guide",
            SkillTarget::Universal,
            false,
        )
        .unwrap();
        assert!(!skills["shared-guide"].universal);
        assert!(shared_dir.join("SKILL.md").is_file());
        assert!(shared_dir.join("scripts/run.sh").is_file());

        // 6. Disable Codex (un-owned standalone copy) -> updates config only, NEVER deletes user's copy!
        set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            "shared-guide",
            SkillTarget::Agent(AgentId::Codex),
            false,
        )
        .unwrap();
        assert!(!skills["shared-guide"].agents.contains(&AgentId::Codex));
        assert!(codex_copy.join("SKILL.md").is_file());

        // 7. Disable Claude Code (Preen-owned mount) -> cleanly unmounts Claude mount, source intact!
        set_skill_target_enabled(
            &paths,
            &mut skills,
            &[],
            &mut mounts,
            &mut legacy,
            MountPolicy::SymlinkPreferred,
            "shared-guide",
            SkillTarget::Agent(AgentId::ClaudeCode),
            false,
        )
        .unwrap();
        assert!(fs::symlink_metadata(&claude_mount).is_err());
        assert!(shared_dir.join("SKILL.md").is_file());
    }
}
