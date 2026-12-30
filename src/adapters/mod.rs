//! Host AI Agent adapters across 17 mainstream clients (`Claude Code`, `Codex CLI`, `Gemini CLI`,
//! `Cursor`, `Windsurf`, `OpenCode`, `Oh My Pi (OMP)`, `Pi Coding Agent`, `Cline`, `Antigravity`,
//! `Kimi Code CLI`, `Claude Desktop`, `VS Code / Copilot`, `Roo Code`, `Zed`, `Trae`, `Kiro`)
//! implementing format-preserving in-place MCP configuration updates, JSONC/TOML parsing, accurate
//! detection, and existing asset discovery.

pub mod antigravity;
pub mod claude_code;
pub mod claude_desktop;
pub mod cline;
pub mod codex;
pub mod cursor;
pub mod gemini_cli;
pub mod json_util;
pub mod kimi_cli;
pub mod kiro;
pub mod omp;
pub mod opencode;
pub mod pi;
pub mod roo_code;
pub mod trae;
pub mod vscode_copilot;
pub mod windsurf;
pub mod zed;

use std::{
    collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher},
    fs,
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::Result;

pub use json_util::{ReadMcpServer, parse_mcp_json_snippet, strip_jsonc};

use crate::{
    core::model::{AgentCapabilities, AgentId, DetectionStatus, McpServerEntry},
    platform::{BackupInfo, PreenPaths, latest_backup_for, restore_latest_backup},
};

/// Discovered Skill folder inside an Agent's `skills/` directory during host scanning.
#[derive(Clone, Debug)]
pub struct DiscoveredAgentSkill {
    pub id: String,
    pub path: PathBuf,
    pub is_symlink: bool,
    pub symlink_target: Option<PathBuf>,
}

/// Unified adapter contract for each supported local AI coding Agent.
pub trait AgentAdapter {
    fn id(&self) -> AgentId;
    fn config_path(&self, paths: &PreenPaths) -> PathBuf;

    /// Primary global skills write directory (`None` for MCP-only clients like Claude Desktop / Zed).
    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf>;

    /// Capability flags describing MCP/Skill/Transport support for this Agent.
    fn capabilities(&self) -> AgentCapabilities {
        self.id().capabilities()
    }

    /// Additional global skill directories read by this Agent (e.g., legacy dirs or `~/.agents/skills`).
    fn extra_skill_read_dirs(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        if self.capabilities().supports_universal_skills {
            vec![paths.universal_skills_dir()]
        } else {
            Vec::new()
        }
    }

    /// Project-relative skill directory convention (e.g. `".claude/skills"`).
    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        None
    }

    /// All MCP config file paths associated with this Agent (multi-IDE extensions like Cline / Roo
    /// Code and dual-path clients like Antigravity return all relevant config files).
    fn all_config_paths(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        vec![self.config_path(paths)]
    }

    /// Returns detailed detection status (`Configured`, `Installed`, or `NotFound`).
    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus;

    /// Returns `true` if the Agent is configured or installed on this machine.
    fn is_detected(&self, paths: &PreenPaths) -> bool {
        self.detection_status(paths).is_detected()
    }

    /// Reads all MCP server entries including disabled servers.
    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>>;

    /// Reads active (non-disabled) MCP server entries currently defined in the Agent's config.
    fn read_mcp_servers(&self, paths: &PreenPaths) -> Result<BTreeMap<String, McpServerEntry>> {
        Ok(self
            .read_mcp_servers_detailed(paths)?
            .into_iter()
            .filter(|(_, s)| !s.disabled)
            .map(|(k, s)| (k, s.entry))
            .collect())
    }

    /// Upserts (`Some(entry)`) or removes (`None`) a single MCP server key in-place inside the
    /// Agent's native config file, preserving unmanaged keys/comments and creating a rolling backup.
    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()>;

    /// Lists all valid `SKILL.md` directories currently present inside the Agent's primary `skills/` folder.
    fn scan_skills_dir(&self, paths: &PreenPaths) -> Vec<DiscoveredAgentSkill> {
        let Some(dir) = self.skills_dir(paths) else {
            return Vec::new();
        };
        scan_flat_skills_dir(&dir)
    }

    fn latest_backup(&self, paths: &PreenPaths) -> Option<BackupInfo> {
        let cfg = self.config_path(paths);
        latest_backup_for(&cfg, &paths.agent_backup_dir(self.id()))
    }

    fn restore_backup(&self, paths: &PreenPaths) -> Result<PathBuf> {
        let cfg = self.config_path(paths);
        restore_latest_backup(&cfg, &paths.agent_backup_dir(self.id()))
    }
}

/// Scans a single flat `skills/` directory for valid `SKILL.md` subdirectories (including symlinks).
pub fn scan_flat_skills_dir(dir: &Path) -> Vec<DiscoveredAgentSkill> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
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
        if path.join("SKILL.md").is_file() || path.join("skill.md").is_file() {
            out.push(DiscoveredAgentSkill {
                id: name.to_string(),
                path,
                is_symlink,
                symlink_target,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn adapter_for(id: AgentId) -> &'static dyn AgentAdapter {
    match id {
        AgentId::ClaudeCode => &claude_code::ClaudeCodeAdapter,
        AgentId::Codex => &codex::CodexAdapter,
        AgentId::GeminiCli => &gemini_cli::GeminiCliAdapter,
        AgentId::Cursor => &cursor::CursorAdapter,
        AgentId::Windsurf => &windsurf::WindsurfAdapter,
        AgentId::OpenCode => &opencode::OpenCodeAdapter,
        AgentId::Omp => &omp::OmpAdapter,
        AgentId::Pi => &pi::PiAdapter,
        AgentId::Cline => &cline::ClineAdapter,
        AgentId::Antigravity => &antigravity::AntigravityAdapter,
        AgentId::KimiCli => &kimi_cli::KimiCliAdapter,
        AgentId::ClaudeDesktop => &claude_desktop::ClaudeDesktopAdapter,
        AgentId::VsCodeCopilot => &vscode_copilot::VsCodeCopilotAdapter,
        AgentId::RooCode => &roo_code::RooCodeAdapter,
        AgentId::Zed => &zed::ZedAdapter,
        AgentId::Trae => &trae::TraeAdapter,
        AgentId::Kiro => &kiro::KiroAdapter,
    }
}

/// Computes a lightweight metadata fingerprint (`mtime` + size + child names + symlink targets +
/// `SKILL.md` mtimes) across Preen's `preen.toml`/`state.json`, universal `~/.agents/skills`, and
/// all 17 host Agent configs and skill folders without parsing file contents.
pub fn compute_host_fingerprint(paths: &PreenPaths) -> u64 {
    compute_host_fingerprint_with_extra_dirs(paths, &[])
}

/// Extended metadata fingerprint also watching user-configured custom skill directories.
pub fn compute_host_fingerprint_with_extra_dirs(
    paths: &PreenPaths,
    extra_skill_dirs: &[PathBuf],
) -> u64 {
    let mut hasher = DefaultHasher::new();

    hash_meta(&paths.preen_toml_path(), &mut hasher);
    hash_meta(&paths.state_json_path(), &mut hasher);
    hash_meta(&paths.quota_json_path(), &mut hasher);
    let wf_dir = paths.workflows_store_dir();
    hash_meta(&wf_dir, &mut hasher);
    if let Ok(entries) = fs::read_dir(&wf_dir) {
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort();
        for child in children {
            child.file_name().hash(&mut hasher);
            hash_meta(&child, &mut hasher);
        }
    }

    let mut config_files = BTreeSet::new();
    let mut skill_dirs = BTreeSet::new();
    skill_dirs.insert(paths.universal_skills_dir());
    skill_dirs.insert(paths.skills_store_dir());
    for extra in extra_skill_dirs {
        skill_dirs.insert(extra.clone());
    }

    for agent in AgentId::ALL {
        let adapter = adapter_for(agent);
        for cfg in adapter.all_config_paths(paths) {
            config_files.insert(cfg);
        }
        if let Some(dir) = adapter.skills_dir(paths) {
            skill_dirs.insert(dir);
        }
        for extra in adapter.extra_skill_read_dirs(paths) {
            skill_dirs.insert(extra);
        }
    }

    for cfg in config_files {
        hash_meta(&cfg, &mut hasher);
    }

    for dir in skill_dirs {
        hash_meta(&dir, &mut hasher);
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            children.sort();
            for child in children {
                child.file_name().hash(&mut hasher);
                hash_meta(&child, &mut hasher);
                if let Ok(target) = fs::read_link(&child) {
                    target.hash(&mut hasher);
                }
                let skill_md = child.join("SKILL.md");
                if skill_md.exists() {
                    hash_meta(&skill_md, &mut hasher);
                }
            }
        }
    }

    hasher.finish()
}

fn hash_meta(p: &Path, h: &mut DefaultHasher) {
    p.hash(h);
    match fs::symlink_metadata(p) {
        Ok(meta) => {
            true.hash(h);
            meta.len().hash(h);
            if let Ok(mtime) = meta.modified()
                && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
            {
                dur.as_secs().hash(h);
                dur.subsec_nanos().hash(h);
            }
        }
        Err(_) => false.hash(h),
    }
}
