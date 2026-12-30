//! Mainstream Skill directory registry, bounded cycle-safe `SKILL.md` scanner,
//! canonical symlink attribution, deduplication/precedence engine, conflict detection,
//! and custom skill source directory management.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    adapters::adapter_for,
    core::{
        model::{
            AgentId, SkillEntry, SkillSource, SkillSourceDirConfig, SkillSourceDirKind, SkillTarget,
        },
        skill_store::{
            SkillFrontmatterMeta, SkillPackageFiles, collapse_single_line, collect_package_files,
            find_skill_markdown_file, inspect_skill_detailed, parse_skill_markdown,
            slugify_skill_id,
        },
    },
    platform::{PreenPaths, expand_tilde, validate_safe_slug},
};

pub use crate::core::skill_store::compute_skill_content_hash;

/// Standard project-relative Skill directories scanned inside registered `ProjectWorkspace` roots.
pub const KNOWN_PROJECT_SKILL_DIRS: &[&str] = &[
    ".agents/skills",
    ".claude/skills",
    ".codex/skills",
    ".gemini/skills",
    ".agent/skills",
    ".cursor/skills",
    ".windsurf/skills",
    ".opencode/skills",
    ".omp/skills",
    ".pi/skills",
    ".cline/skills",
    ".roo/skills",
    ".github/skills",
    ".trae/skills",
    ".kiro/skills",
    ".kimi-code/skills",
    ".goose/skills",
];

const IGNORED_SCAN_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
    ".DS_Store",
    "Thumbs.db",
    ".omp-managed",
    ".teamai-preapproved",
];

/// Visibility scope of a Skill or Skill directory.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkillScope {
    Global,
    Project { workspace: PathBuf },
}

/// Origin category of a scanned Skill directory.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkillDirectoryOrigin {
    PreenStore,
    UniversalGlobal,
    AgentGlobal {
        agent: AgentId,
    },
    AgentExtraRead {
        agent: AgentId,
    },
    BuiltinExternalAgent {
        id: String,
        label: String,
    },
    CustomSource {
        source_id: String,
        label: String,
    },
    ProjectDir {
        workspace: PathBuf,
        rel_dir: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_id: Option<String>,
    },
}

impl SkillDirectoryOrigin {
    pub fn display_label(&self) -> String {
        match self {
            Self::PreenStore => "Preen Store".to_string(),
            Self::UniversalGlobal => "Universal (~/.agents/skills)".to_string(),
            Self::AgentGlobal { agent } => agent.display_name().to_string(),
            Self::AgentExtraRead { agent } => format!("{} (Extra)", agent.display_name()),
            Self::BuiltinExternalAgent { label, .. } => label.clone(),
            Self::CustomSource { label, .. } => label.clone(),
            Self::ProjectDir {
                workspace, rel_dir, ..
            } => {
                let ws_name = workspace
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("project");
                format!("{ws_name}/{rel_dir}")
            }
        }
    }
}

/// Metadata for a known or custom Skill directory in the catalog.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillDirectoryEntry {
    pub origin: SkillDirectoryOrigin,
    pub label: String,
    pub path: PathBuf,
    pub scope: SkillScope,
    pub exists: bool,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writable_target: Option<SkillTarget>,
    pub recursive: bool,
    pub max_depth: u8,
}

/// Single on-disk Skill instance discovered inside a scanned directory.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScannedSkillLocation {
    pub id: String,
    pub path: PathBuf,
    pub rel_path: String,
    pub origin: SkillDirectoryOrigin,
    pub scope: SkillScope,
    pub is_symlink: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink_target: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_dir: Option<PathBuf>,
    pub is_broken_symlink: bool,
    pub is_system_builtin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    pub skill_md_case_warning: bool,
}

/// Bounded scan controls for `scan_directory_for_skills`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScanDirOptions {
    pub max_depth: usize,
    pub allow_root_skill: bool,
    pub include_broken_symlinks: bool,
    pub compute_hash: bool,
}

impl Default for ScanDirOptions {
    fn default() -> Self {
        Self {
            max_depth: 2,
            allow_root_skill: false,
            include_broken_symlinks: true,
            compute_hash: true,
        }
    }
}

/// Attribution classifying where a Skill in the unified catalog originates from.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkillAttribution {
    ManagedStore,
    ManagedLocalExternal {
        short_path: String,
    },
    ManagedGit {
        repo: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    ManagedExternal {
        source_id: String,
    },
    ExternalDiscovered {
        primary_label: String,
    },
}

/// Detected content divergence when the same Skill ID exists across multiple backing directories
/// with different content hashes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillConflict {
    pub skill_id: String,
    pub primary_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_hash: Option<String>,
    pub divergent_locations: Vec<ScannedSkillLocation>,
}

/// Unified deduplicated Skill entry combining Preen-managed skills and externally discovered
/// skills across universal, agent, custom, and project directories.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CatalogSkillItem {
    pub id: String,
    pub name: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub scope: SkillScope,
    pub is_managed: bool,
    pub attribution: SkillAttribution,
    pub authoritative_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_dir: Option<PathBuf>,
    pub exists_on_disk: bool,
    pub universal: bool,
    pub agents: BTreeSet<AgentId>,
    /// Agents that inherit this skill via `~/.agents/skills/<id>` without needing direct mounts.
    pub active_via_universal_agents: BTreeSet<AgentId>,
    /// All discovered filesystem locations for this skill (symlinks, copies, external sources).
    pub locations: Vec<ScannedSkillLocation>,
    pub has_conflict: bool,
    pub meta: SkillFrontmatterMeta,
    pub package_files: SkillPackageFiles,
    pub markdown_body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parse_warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_subpath: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
}

/// Full snapshot returned by `build_skill_catalog` for GUI, CLI, and sync tooling.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SkillCatalogSnapshot {
    pub directories: Vec<SkillDirectoryEntry>,
    pub skills: Vec<CatalogSkillItem>,
    pub conflicts: Vec<SkillConflict>,
    pub broken_symlinks: Vec<ScannedSkillLocation>,
    pub managed_count: usize,
    pub external_count: usize,
}

/// Returns the platform-appropriate global Goose skills directory (`~/.config/goose/skills` on
/// Unix/macOS; `%APPDATA%\Block\goose\config\skills` fallback on Windows).
pub fn goose_global_skills_dir(paths: &PreenPaths) -> PathBuf {
    let xdg_candidate = paths.xdg_config_dir().join("goose").join("skills");
    if cfg!(windows) {
        let roaming = paths
            .roaming_config_dir()
            .join("Block")
            .join("goose")
            .join("config")
            .join("skills");
        if roaming.exists() || !xdg_candidate.exists() {
            return roaming;
        }
    }
    xdg_candidate
}

/// Enumerates all built-in mainstream global Skill directories (universal `~/.agents/skills`,
/// all 17 `AgentId` native & extra read dirs, plus Goose).
pub fn builtin_skill_directories(paths: &PreenPaths) -> Vec<SkillDirectoryEntry> {
    let mut dirs = Vec::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    let mut push_unique_dir = |entry: SkillDirectoryEntry| {
        let key = fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
        if seen_paths.insert(key) {
            dirs.push(entry);
        }
    };

    // 1. Cross-agent universal standard directory (~/.agents/skills)
    let universal_path = paths.universal_skills_dir();
    push_unique_dir(SkillDirectoryEntry {
        origin: SkillDirectoryOrigin::UniversalGlobal,
        label: "Universal (~/.agents/skills)".to_string(),
        exists: universal_path.is_dir(),
        path: universal_path,
        scope: SkillScope::Global,
        enabled: true,
        writable_target: Some(SkillTarget::Universal),
        recursive: true,
        max_depth: 2,
    });

    // 2. Primary native global skill directory for every skill-capable AgentId
    for agent in AgentId::ALL {
        let adapter = adapter_for(agent);
        if let Some(primary) = adapter.skills_dir(paths) {
            push_unique_dir(SkillDirectoryEntry {
                origin: SkillDirectoryOrigin::AgentGlobal { agent },
                label: agent.display_name().to_string(),
                exists: primary.is_dir(),
                path: primary,
                scope: SkillScope::Global,
                enabled: true,
                writable_target: Some(SkillTarget::Agent(agent)),
                recursive: true,
                max_depth: 2,
            });
        }
    }

    // 3. Extra/legacy global read dirs (e.g. Antigravity ~/.gemini/config/skills)
    for agent in AgentId::ALL {
        let adapter = adapter_for(agent);
        for extra in adapter.extra_skill_read_dirs(paths) {
            push_unique_dir(SkillDirectoryEntry {
                origin: SkillDirectoryOrigin::AgentExtraRead { agent },
                label: format!("{} (Extra)", agent.display_name()),
                exists: extra.is_dir(),
                path: extra,
                scope: SkillScope::Global,
                enabled: true,
                writable_target: None,
                recursive: true,
                max_depth: 2,
            });
        }
    }

    // 4. Built-in external mainstream agent dir (Goose)
    let goose_dir = goose_global_skills_dir(paths);
    push_unique_dir(SkillDirectoryEntry {
        origin: SkillDirectoryOrigin::BuiltinExternalAgent {
            id: "goose".to_string(),
            label: "Goose".to_string(),
        },
        label: "Goose".to_string(),
        exists: goose_dir.is_dir(),
        path: goose_dir,
        scope: SkillScope::Global,
        enabled: true,
        writable_target: None,
        recursive: true,
        max_depth: 2,
    });

    dirs
}

/// Expands user-configured `SkillSourceDirConfig` entries into concrete `SkillDirectoryEntry`
/// descriptors (`Directory` and `ProjectWorkspace` modes).
pub fn resolve_custom_source_directories(
    paths: &PreenPaths,
    sources: &[SkillSourceDirConfig],
) -> Vec<SkillDirectoryEntry> {
    let mut out = Vec::new();
    for src in sources {
        let resolved_root = expand_tilde(&src.path, &paths.home_dir);
        let depth = src.max_depth.clamp(1, 5);
        match src.kind {
            SkillSourceDirKind::Directory => {
                out.push(SkillDirectoryEntry {
                    origin: SkillDirectoryOrigin::CustomSource {
                        source_id: src.id.clone(),
                        label: src.label.clone(),
                    },
                    label: src.label.clone(),
                    exists: resolved_root.is_dir(),
                    path: resolved_root,
                    scope: SkillScope::Global,
                    enabled: src.enabled,
                    writable_target: None,
                    recursive: src.recursive,
                    max_depth: if src.recursive { depth } else { 1 },
                });
            }
            SkillSourceDirKind::ProjectWorkspace => {
                for &rel in KNOWN_PROJECT_SKILL_DIRS {
                    let candidate = resolved_root.join(rel);
                    if candidate.is_dir() {
                        out.push(SkillDirectoryEntry {
                            origin: SkillDirectoryOrigin::ProjectDir {
                                workspace: resolved_root.clone(),
                                rel_dir: rel.to_string(),
                                source_id: Some(src.id.clone()),
                            },
                            label: format!("{} ({rel})", src.label),
                            exists: true,
                            path: candidate,
                            scope: SkillScope::Project {
                                workspace: resolved_root.clone(),
                            },
                            enabled: src.enabled,
                            writable_target: None,
                            recursive: src.recursive,
                            max_depth: if src.recursive { depth } else { 1 },
                        });
                    }
                }
            }
        }
    }
    out
}

/// Scans `root` for Skill directories containing `SKILL.md` (bounded depth, symlink-cycle safe,
/// resolving relative symlink chains and explicitly reporting broken symlinks).
pub fn scan_directory_for_skills(
    root: &Path,
    origin: SkillDirectoryOrigin,
    scope: SkillScope,
    opts: &ScanDirOptions,
) -> Vec<ScannedSkillLocation> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    if let Ok(canon) = fs::canonicalize(root) {
        visited.insert(canon);
    }

    if opts.allow_root_skill
        && let Some((_, non_canonical_case)) = find_skill_markdown_file(root)
    {
        let id = root
            .file_name()
            .and_then(|n| n.to_str())
            .map(slugify_skill_id)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "skill".to_string());
        let sym_meta = fs::symlink_metadata(root).ok();
        let is_symlink = sym_meta
            .as_ref()
            .is_some_and(crate::platform::is_link_or_junction);
        let symlink_target = if is_symlink {
            fs::read_link(root).ok()
        } else {
            None
        };
        let canonical_dir = fs::canonicalize(root).ok();
        let content_hash = if opts.compute_hash {
            compute_skill_content_hash(root).ok()
        } else {
            None
        };
        out.push(ScannedSkillLocation {
            id,
            path: root.to_path_buf(),
            rel_path: ".".to_string(),
            origin,
            scope,
            is_symlink,
            symlink_target,
            canonical_dir,
            is_broken_symlink: false,
            is_system_builtin: false,
            content_hash,
            skill_md_case_warning: non_canonical_case,
        });
        return out;
    }

    let bound = opts.max_depth.clamp(1, 5);
    scan_dir_inner(
        root,
        root,
        &origin,
        &scope,
        opts,
        bound,
        1,
        &mut visited,
        &mut out,
    );
    out.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.path.cmp(&b.path)));
    out
}

#[allow(clippy::too_many_arguments)]
fn scan_dir_inner(
    root: &Path,
    current: &Path,
    origin: &SkillDirectoryOrigin,
    scope: &SkillScope,
    opts: &ScanDirOptions,
    max_depth: usize,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<ScannedSkillLocation>,
) {
    if depth > max_depth || out.len() >= 400 {
        return;
    }
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();

    for path in paths {
        if out.len() >= 400 {
            break;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Skip internal/hidden directories (including Codex's `.system` builtin dir)
        if name == ".system" || name.starts_with('.') || IGNORED_SCAN_DIRS.contains(&name) {
            continue;
        }
        let Ok(sym_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let is_symlink = crate::platform::is_link_or_junction(&sym_meta);
        let symlink_target = if is_symlink {
            fs::read_link(&path).ok()
        } else {
            None
        };
        let canonical_dir = fs::canonicalize(&path).ok();
        let rel_path = path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| name.to_string());

        if is_symlink && canonical_dir.is_none() {
            if opts.include_broken_symlinks {
                out.push(ScannedSkillLocation {
                    id: slugify_or_raw(name),
                    path,
                    rel_path,
                    origin: origin.clone(),
                    scope: scope.clone(),
                    is_symlink: true,
                    symlink_target,
                    canonical_dir: None,
                    is_broken_symlink: true,
                    is_system_builtin: false,
                    content_hash: None,
                    skill_md_case_warning: false,
                });
            }
            continue;
        }

        let is_dir = fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
        if !is_dir {
            continue;
        }

        if let Some((_, non_canonical_case)) = find_skill_markdown_file(&path) {
            let content_hash = if opts.compute_hash {
                compute_skill_content_hash(&path).ok()
            } else {
                None
            };
            out.push(ScannedSkillLocation {
                id: slugify_or_raw(name),
                path,
                rel_path,
                origin: origin.clone(),
                scope: scope.clone(),
                is_symlink,
                symlink_target,
                canonical_dir,
                is_broken_symlink: false,
                is_system_builtin: false,
                content_hash,
                skill_md_case_warning: non_canonical_case,
            });
            // Stop descending once a directory is itself a Skill package
            continue;
        }

        if depth < max_depth {
            if let Some(canon) = canonical_dir
                && !visited.insert(canon)
            {
                continue;
            }
            scan_dir_inner(
                root,
                &path,
                origin,
                scope,
                opts,
                max_depth,
                depth + 1,
                visited,
                out,
            );
        }
    }
}

fn slugify_or_raw(name: &str) -> String {
    if validate_safe_slug(name).is_ok() {
        name.trim().to_string()
    } else {
        let slug = slugify_skill_id(name);
        if slug.is_empty() {
            name.trim().to_string()
        } else {
            slug
        }
    }
}

/// Builds the unified, deduplicated Skill catalog combining:
/// 1. Managed skills registered in `preen.toml`
/// 2. Built-in mainstream global directories (`~/.agents/skills`, all 17 `AgentId`s, Goose)
/// 3. Enabled user-configured custom directories & project workspaces
pub fn build_skill_catalog(
    paths: &PreenPaths,
    managed_skills: &BTreeMap<String, SkillEntry>,
    custom_sources: &[SkillSourceDirConfig],
) -> SkillCatalogSnapshot {
    let mut directories = builtin_skill_directories(paths);
    let custom_dirs = resolve_custom_source_directories(paths, custom_sources);
    directories.extend(custom_dirs);

    let custom_order: BTreeMap<String, usize> = custom_sources
        .iter()
        .enumerate()
        .map(|(idx, s)| (s.id.clone(), idx))
        .collect();

    let mut all_locations: Vec<ScannedSkillLocation> = Vec::new();
    let mut broken_symlinks: Vec<ScannedSkillLocation> = Vec::new();

    let workflows_dir = paths.workflows_store_dir();
    let is_compiled_workflow_skill = |skill_id: &str| -> bool {
        !managed_skills.contains_key(skill_id)
            && skill_id
                .strip_prefix("flow-")
                .is_some_and(|wf_id| workflows_dir.join(format!("{wf_id}.toml")).is_file())
    };

    for dir_entry in &directories {
        if !dir_entry.enabled || !dir_entry.exists {
            continue;
        }
        let allow_root_skill =
            matches!(dir_entry.origin, SkillDirectoryOrigin::CustomSource { .. });
        let opts = ScanDirOptions {
            max_depth: usize::from(dir_entry.max_depth.clamp(1, 5)),
            allow_root_skill,
            include_broken_symlinks: true,
            compute_hash: false,
        };
        let scanned = scan_directory_for_skills(
            &dir_entry.path,
            dir_entry.origin.clone(),
            dir_entry.scope.clone(),
            &opts,
        );
        for loc in scanned {
            if loc.scope == SkillScope::Global && is_compiled_workflow_skill(&loc.id) {
                continue;
            }
            if loc.is_broken_symlink {
                broken_symlinks.push(loc);
            } else {
                all_locations.push(loc);
            }
        }
    }

    // Deduplicate SHA-256 computation across symlinked mounts pointing to the same canonical directory
    let mut hash_cache: std::collections::HashMap<PathBuf, Option<String>> =
        std::collections::HashMap::new();
    for loc in &mut all_locations {
        let key = loc
            .canonical_dir
            .clone()
            .unwrap_or_else(|| loc.path.clone());
        let cached = hash_cache
            .entry(key.clone())
            .or_insert_with(|| compute_skill_content_hash(&key).ok())
            .clone();
        loc.content_hash = cached;
    }

    // Group discovered valid locations by `(scope, id)`
    let mut grouped: BTreeMap<(SkillScope, String), Vec<ScannedSkillLocation>> = BTreeMap::new();
    for loc in all_locations {
        grouped
            .entry((loc.scope.clone(), loc.id.clone()))
            .or_default()
            .push(loc);
    }

    // Ensure every managed global skill has a group even if currently unmounted/missing on disk
    for id in managed_skills.keys() {
        grouped.entry((SkillScope::Global, id.clone())).or_default();
    }

    let mut skills = Vec::with_capacity(grouped.len());
    let mut conflicts = Vec::new();
    let mut managed_count = 0usize;
    let mut external_count = 0usize;

    for ((scope, id), mut locs) in grouped {
        locs.sort_by_key(|l| origin_precedence(&l.origin, &custom_order));

        let managed_entry = if scope == SkillScope::Global {
            managed_skills.get(&id)
        } else {
            None
        };

        let has_universal_disk_presence = locs
            .iter()
            .any(|l| matches!(l.origin, SkillDirectoryOrigin::UniversalGlobal));

        if let Some(entry) = managed_entry {
            managed_count += 1;
            let detailed = inspect_skill_detailed(paths, &id, entry, custom_sources);
            let auth_dir = detailed.inspection.resolved_dir.clone();
            let auth_canon = fs::canonicalize(&auth_dir).ok();
            let auth_hash = detailed.content_hash.clone();

            let attribution = match &entry.source {
                SkillSource::Local { .. } => {
                    if paths.is_materialized_in_standard_skills_store(&auth_dir) {
                        SkillAttribution::ManagedStore
                    } else {
                        let display_target = auth_canon.as_deref().unwrap_or(auth_dir.as_path());
                        let parent_short = display_target
                            .parent()
                            .map(|p| paths.shorten_home(p))
                            .unwrap_or_else(|| paths.shorten_home(display_target));
                        SkillAttribution::ManagedLocalExternal {
                            short_path: parent_short,
                        }
                    }
                }
                SkillSource::Git { repo, commit, .. } => SkillAttribution::ManagedGit {
                    repo: repo.clone(),
                    commit: commit.clone(),
                },
                SkillSource::ExternalDir { source_id, .. } => SkillAttribution::ManagedExternal {
                    source_id: source_id.clone(),
                },
            };

            let divergent =
                find_divergent_locations(&locs, auth_canon.as_deref(), auth_hash.as_deref());
            let has_conflict = !divergent.is_empty();
            if has_conflict {
                conflicts.push(SkillConflict {
                    skill_id: id.clone(),
                    primary_path: auth_dir.clone(),
                    primary_hash: auth_hash.clone(),
                    divergent_locations: divergent,
                });
            }

            let universal_active = entry.universal || has_universal_disk_presence;
            let active_via_universal_agents =
                universal_inherited_agents(universal_active, &entry.agents);

            skills.push(CatalogSkillItem {
                id: id.clone(),
                name: detailed.inspection.name,
                summary: detailed.inspection.summary,
                description: entry.description.clone(),
                tags: detailed.inspection.tags,
                scope,
                is_managed: true,
                attribution,
                authoritative_dir: auth_dir,
                canonical_dir: auth_canon,
                exists_on_disk: detailed.inspection.exists_on_disk,
                universal: universal_active,
                agents: entry.agents.clone(),
                active_via_universal_agents,
                locations: locs,
                has_conflict,
                meta: detailed.meta,
                package_files: detailed.package_files,
                markdown_body: detailed.inspection.markdown_body,
                parse_warnings: detailed.parse_warnings,
                content_hash: auth_hash,
                git_repo: detailed.inspection.git_repo,
                git_subpath: detailed.inspection.git_subpath,
                git_ref: detailed.inspection.git_ref,
                git_commit: detailed.inspection.git_commit,
            });
        } else {
            let Some(primary) = locs.first().cloned() else {
                continue;
            };
            external_count += 1;

            let auth_dir = primary
                .canonical_dir
                .clone()
                .unwrap_or_else(|| primary.path.clone());
            let auth_canon = primary.canonical_dir.clone();
            let auth_hash = primary.content_hash.clone();

            let mut parsed = find_skill_markdown_file(&auth_dir)
                .and_then(|(md, non_canon)| {
                    fs::read_to_string(&md).ok().map(|raw| {
                        let mut p = parse_skill_markdown(&raw);
                        if non_canon {
                            p.parse_warnings.push(
                                "检测到非标准文件名 `skill.md`，建议使用大写 `SKILL.md`"
                                    .to_string(),
                            );
                        }
                        p
                    })
                })
                .unwrap_or_default();

            let package_files = collect_package_files(&auth_dir);
            let summary = parsed
                .summary
                .clone()
                .or_else(|| parsed.description.as_deref().map(collapse_single_line))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "外部发现的 SKILL.md 技能包".to_string());

            let mut agents = BTreeSet::new();
            for loc in &locs {
                if let SkillDirectoryOrigin::AgentGlobal { agent }
                | SkillDirectoryOrigin::AgentExtraRead { agent } = loc.origin
                {
                    agents.insert(agent);
                }
            }

            let divergent =
                find_divergent_locations(&locs, auth_canon.as_deref(), auth_hash.as_deref());
            let has_conflict = !divergent.is_empty();
            if has_conflict {
                conflicts.push(SkillConflict {
                    skill_id: id.clone(),
                    primary_path: auth_dir.clone(),
                    primary_hash: auth_hash.clone(),
                    divergent_locations: divergent,
                });
            }

            let active_via_universal_agents =
                universal_inherited_agents(has_universal_disk_presence, &agents);

            let name = parsed.name.take().unwrap_or_else(|| id.clone());
            skills.push(CatalogSkillItem {
                id,
                name,
                summary,
                description: parsed.description,
                tags: parsed.tags,
                scope,
                is_managed: false,
                attribution: SkillAttribution::ExternalDiscovered {
                    primary_label: primary.origin.display_label(),
                },
                authoritative_dir: auth_dir,
                canonical_dir: auth_canon,
                exists_on_disk: true,
                universal: has_universal_disk_presence,
                agents,
                active_via_universal_agents,
                locations: locs,
                has_conflict,
                meta: parsed.meta,
                package_files,
                markdown_body: parsed.body,
                parse_warnings: parsed.parse_warnings,
                content_hash: auth_hash,
                git_repo: None,
                git_subpath: None,
                git_ref: None,
                git_commit: None,
            });
        }
    }

    skills.sort_by(|a, b| {
        b.is_managed
            .cmp(&a.is_managed)
            .then_with(|| a.scope.cmp(&b.scope))
            .then_with(|| a.id.cmp(&b.id))
    });

    SkillCatalogSnapshot {
        directories,
        skills,
        conflicts,
        broken_symlinks,
        managed_count,
        external_count,
    }
}

fn origin_precedence(
    origin: &SkillDirectoryOrigin,
    custom_order: &BTreeMap<String, usize>,
) -> usize {
    match origin {
        SkillDirectoryOrigin::PreenStore => 0,
        SkillDirectoryOrigin::CustomSource { source_id, .. } => {
            10 + custom_order.get(source_id).copied().unwrap_or(500)
        }
        SkillDirectoryOrigin::UniversalGlobal => 1000,
        SkillDirectoryOrigin::AgentGlobal { agent } => {
            2000 + AgentId::ALL.iter().position(|a| a == agent).unwrap_or(99)
        }
        SkillDirectoryOrigin::AgentExtraRead { agent } => {
            3000 + AgentId::ALL.iter().position(|a| a == agent).unwrap_or(99)
        }
        SkillDirectoryOrigin::BuiltinExternalAgent { .. } => 4000,
        SkillDirectoryOrigin::ProjectDir { .. } => 5000,
    }
}

fn find_divergent_locations(
    locations: &[ScannedSkillLocation],
    primary_canon: Option<&Path>,
    primary_hash: Option<&str>,
) -> Vec<ScannedSkillLocation> {
    let mut out = Vec::new();
    for loc in locations {
        if loc.is_broken_symlink {
            continue;
        }
        // Symlinks resolving to the exact same canonical directory are identical (zero conflict)
        if let (Some(a), Some(b)) = (primary_canon, loc.canonical_dir.as_deref())
            && a == b
        {
            continue;
        }
        // Copies with identical content hashes are also non-conflicting
        if let (Some(ha), Some(hb)) = (primary_hash, loc.content_hash.as_deref())
            && ha == hb
        {
            continue;
        }
        out.push(loc.clone());
    }
    out
}

fn universal_inherited_agents(
    universal_active: bool,
    direct_agents: &BTreeSet<AgentId>,
) -> BTreeSet<AgentId> {
    if !universal_active {
        return BTreeSet::new();
    }
    AgentId::ALL
        .into_iter()
        .filter(|agent| agent.supports_universal_skills() && !direct_agents.contains(agent))
        .collect()
}

/// Adds a user-configured custom Skill directory or project workspace to `sources`, validating
/// path existence, deduplicating by canonical path, and generating a safe unique ID.
pub fn add_custom_skill_source(
    paths: &PreenPaths,
    sources: &mut Vec<SkillSourceDirConfig>,
    raw_path: &str,
    label: Option<&str>,
    kind: SkillSourceDirKind,
    recursive: bool,
    max_depth: u8,
) -> Result<SkillSourceDirConfig> {
    let expanded = expand_tilde(raw_path, &paths.home_dir);
    if !expanded.is_dir() {
        bail!("自定义技能目录不存在或不是目录：{}", expanded.display());
    }
    let canon_new = fs::canonicalize(&expanded).unwrap_or_else(|_| expanded.clone());
    for existing in sources.iter() {
        let existing_path = expand_tilde(&existing.path, &paths.home_dir);
        let canon_existing = fs::canonicalize(&existing_path).unwrap_or(existing_path);
        if canon_existing == canon_new {
            bail!("目录已登记为技能源 `{}`（{}）", existing.label, existing.id);
        }
    }

    let derived_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            expanded
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "custom-skills".to_string());

    let base_slug = {
        let s = slugify_skill_id(&derived_label);
        if s.is_empty() {
            "custom-skills".to_string()
        } else {
            s
        }
    };
    let mut unique_id = base_slug.clone();
    let mut suffix = 2usize;
    while sources.iter().any(|s| s.id == unique_id) || unique_id == "universal" {
        unique_id = format!("{base_slug}-{suffix}");
        suffix += 1;
    }
    validate_safe_slug(&unique_id)?;

    let cfg = SkillSourceDirConfig {
        id: unique_id,
        label: derived_label,
        path: paths.shorten_home(&expanded),
        kind,
        enabled: true,
        recursive,
        max_depth: max_depth.clamp(1, 5),
    };
    sources.push(cfg.clone());
    Ok(cfg)
}

/// Enables or disables a custom skill source directory by `source_id`.
pub fn set_custom_skill_source_enabled(
    sources: &mut [SkillSourceDirConfig],
    source_id: &str,
    enabled: bool,
) -> Result<SkillSourceDirConfig> {
    let Some(entry) = sources.iter_mut().find(|s| s.id == source_id) else {
        bail!("未找到自定义技能源 `{source_id}`");
    };
    entry.enabled = enabled;
    Ok(entry.clone())
}

/// Removes a custom skill source directory by `source_id`.
pub fn remove_custom_skill_source(
    sources: &mut Vec<SkillSourceDirConfig>,
    source_id: &str,
) -> Result<SkillSourceDirConfig> {
    let Some(pos) = sources.iter().position(|s| s.id == source_id) else {
        bail!("未找到自定义技能源 `{source_id}`");
    };
    Ok(sources.remove(pos))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn deduplicates_symlink_chains_and_detects_conflicts_and_broken_links() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Seed external hub ~/.skillshub/orca-cli
        let hub = paths.home_dir.join(".skillshub");
        let hub_orca = hub.join("orca-cli");
        fs::create_dir_all(&hub_orca).unwrap();
        fs::write(
            hub_orca.join("SKILL.md"),
            "---\nname: orca-cli\ndescription: Orca CLI workflow\n---\n# Orca\n",
        )
        .unwrap();

        // Mount into ~/.agents/skills/orca-cli -> ~/.skillshub/orca-cli
        let univ = paths.universal_skills_dir();
        fs::create_dir_all(&univ).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&hub_orca, univ.join("orca-cli")).unwrap();

        // Relative symlink chain: ~/.claude/skills/orca-cli -> ../../.agents/skills/orca-cli
        let claude_skills = paths.home_dir.join(".claude").join("skills");
        fs::create_dir_all(&claude_skills).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            PathBuf::from("../../.agents/skills/orca-cli"),
            claude_skills.join("orca-cli"),
        )
        .unwrap();

        // Broken symlink in ~/.claude/skills/dangling
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            paths.home_dir.join("does-not-exist"),
            claude_skills.join("dangling"),
        )
        .unwrap();

        // Conflicting skill in ~/.codex/skills/clash vs ~/.claude/skills/clash
        let codex_clash = paths.home_dir.join(".codex").join("skills").join("clash");
        let claude_clash = claude_skills.join("clash");
        fs::create_dir_all(&codex_clash).unwrap();
        fs::create_dir_all(&claude_clash).unwrap();
        fs::write(
            claude_clash.join("SKILL.md"),
            "---\nname: clash\ndescription: Claude version\n---\n# V1\n",
        )
        .unwrap();
        fs::write(
            codex_clash.join("SKILL.md"),
            "---\nname: clash\ndescription: Codex diverged version\n---\n# V2\n",
        )
        .unwrap();

        // Codex .system dir should be ignored
        let codex_sys = paths
            .home_dir
            .join(".codex")
            .join("skills")
            .join(".system")
            .join("builtin-helper");
        fs::create_dir_all(&codex_sys).unwrap();
        fs::write(
            codex_sys.join("SKILL.md"),
            "---\nname: builtin-helper\ndescription: System builtin\n---\n",
        )
        .unwrap();

        let mut custom_sources = Vec::new();
        let added = add_custom_skill_source(
            &paths,
            &mut custom_sources,
            "~/.skillshub",
            Some("Skillshub"),
            SkillSourceDirKind::Directory,
            true,
            3,
        )
        .unwrap();
        assert_eq!(added.id, "skillshub");

        let snap = build_skill_catalog(&paths, &BTreeMap::new(), &custom_sources);

        // Builtin `.system` skill ignored
        assert!(!snap.skills.iter().any(|s| s.id == "builtin-helper"));

        // `orca-cli` collapsed with zero conflict across hub + universal + claude relative symlink
        #[cfg(unix)]
        {
            let orca = snap.skills.iter().find(|s| s.id == "orca-cli").unwrap();
            assert!(!orca.has_conflict);
            assert!(orca.universal);
            assert!(orca.active_via_universal_agents.contains(&AgentId::Codex));
            assert!(
                !orca
                    .active_via_universal_agents
                    .contains(&AgentId::ClaudeCode)
            );
            assert!(snap.broken_symlinks.iter().any(|b| b.id == "dangling"));
        }

        // `clash` flagged as conflict
        let clash = snap.skills.iter().find(|s| s.id == "clash").unwrap();
        assert!(clash.has_conflict);
        assert!(snap.conflicts.iter().any(|c| c.skill_id == "clash"));
    }

    #[test]
    fn scans_project_workspace_and_respects_enable_disable() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        let repo = tmp.path().join("demo-repo");
        fs::create_dir_all(repo.join(".agents/skills/repo-flow")).unwrap();
        fs::write(
            repo.join(".agents/skills/repo-flow/SKILL.md"),
            "---\nname: repo-flow\ndescription: Project workflow\n---\n# Flow\n",
        )
        .unwrap();

        let mut sources = Vec::new();
        let cfg = add_custom_skill_source(
            &paths,
            &mut sources,
            &repo.display().to_string(),
            Some("Demo Repo"),
            SkillSourceDirKind::ProjectWorkspace,
            true,
            2,
        )
        .unwrap();

        let snap_on = build_skill_catalog(&paths, &BTreeMap::new(), &sources);
        let item = snap_on.skills.iter().find(|s| s.id == "repo-flow").unwrap();
        assert!(matches!(item.scope, SkillScope::Project { .. }));

        set_custom_skill_source_enabled(&mut sources, &cfg.id, false).unwrap();
        let snap_off = build_skill_catalog(&paths, &BTreeMap::new(), &sources);
        assert!(!snap_off.skills.iter().any(|s| s.id == "repo-flow"));

        remove_custom_skill_source(&mut sources, &cfg.id).unwrap();
        assert!(sources.is_empty());
    }
}
