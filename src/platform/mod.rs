//! Cross-platform storage paths, rolling-backup atomic file replacement, directory symlink/copy
//! mounting, authenticated single-instance locking, and OS desktop/console integration.

#[cfg(target_os = "linux")]
pub mod desktop_entry;
pub mod instance;
pub mod windows_entry;

pub use instance::{SingleInstanceGuard, try_wake_running_instance};

use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::Write,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::core::model::{AgentId, MountPolicy};

/// Validates a single filesystem-safe path segment (Skill directory ID) to prevent path traversal.
pub fn validate_safe_slug(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("名称不能为空");
    }
    if trimmed == "." || trimmed == ".." || trimmed.len() > 96 {
        bail!("名称不合法：{trimmed}");
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        bail!("名称仅允许字母、数字、连字符(-)、下划线(_)与点号(.)：{trimmed}");
    }
    Ok(trimmed)
}

/// Validates an MCP server key name. Unlike filesystem slugs, MCP keys in host configs commonly
/// contain `@`, `/`, `:`, `+`, or spaces (e.g. `@anthropic/mcp`, `Context 7`, `github:mcp`).
/// Rejects empty names, control characters, backslashes, and `..` traversal sequences.
pub fn validate_safe_mcp_key(raw: &str) -> Result<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("MCP 服务名称不能为空");
    }
    if trimmed == "." || trimmed == ".." || trimmed.len() > 128 {
        bail!("MCP 服务名称不合法：{trimmed}");
    }
    if trimmed.contains("..") || trimmed.contains('\\') || trimmed.chars().any(char::is_control) {
        bail!("MCP 服务名称包含非法控制字符或路径穿越片段：{trimmed}");
    }
    Ok(trimmed)
}

/// Resolves canonical config, data, and user-home directories for Preen.
#[derive(Clone, Debug)]
pub struct PreenPaths {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    sandboxed: bool,
}

impl PreenPaths {
    pub fn resolve() -> Result<Self> {
        let sandboxed = non_empty_env("PREEN_HOME_DIR").is_some();
        let home_dir = resolve_home_dir()?;

        let config_dir = if let Some(override_dir) = non_empty_env("PREEN_CONFIG_DIR") {
            PathBuf::from(override_dir)
        } else if cfg!(target_os = "windows") {
            if !sandboxed {
                non_empty_env("APPDATA")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home_dir.join("AppData").join("Roaming"))
            } else {
                home_dir.join("AppData").join("Roaming")
            }
            .join("preen")
        } else {
            if !sandboxed {
                non_empty_env("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home_dir.join(".config"))
            } else {
                home_dir.join(".config")
            }
            .join("preen")
        };

        let data_dir = if let Some(override_dir) = non_empty_env("PREEN_DATA_DIR") {
            PathBuf::from(override_dir)
        } else if cfg!(target_os = "windows") {
            if !sandboxed {
                non_empty_env("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home_dir.join("AppData").join("Local"))
            } else {
                home_dir.join("AppData").join("Local")
            }
            .join("preen")
        } else {
            if !sandboxed {
                non_empty_env("XDG_DATA_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home_dir.join(".local").join("share"))
            } else {
                home_dir.join(".local").join("share")
            }
            .join("preen")
        };

        Ok(Self {
            home_dir,
            config_dir,
            data_dir,
            sandboxed,
        })
    }

    /// Isolated sandbox root for deterministic unit and integration testing.
    pub fn for_root(root: &Path) -> Self {
        let home_dir = root.join("home");
        let config_dir = home_dir.join(".config").join("preen");
        let data_dir = home_dir.join(".local").join("share").join("preen");
        Self {
            home_dir,
            config_dir,
            data_dir,
            sandboxed: true,
        }
    }

    /// Returns `true` when constructed via `for_root()` or `PREEN_HOME_DIR` sandbox override.
    pub const fn is_sandboxed(&self) -> bool {
        self.sandboxed
    }

    /// Reads a host environment variable override only when NOT running inside an isolated sandbox.
    pub fn env_override(&self, key: &str) -> Option<String> {
        if self.sandboxed {
            None
        } else {
            non_empty_env(key)
        }
    }

    /// Resolves the platform XDG-style config directory (`$XDG_CONFIG_HOME` on Unix when not
    /// sandboxed, falling back to `~/.config`).
    pub fn xdg_config_dir(&self) -> PathBuf {
        if !self.sandboxed
            && !cfg!(target_os = "windows")
            && let Some(xdg) = non_empty_env("XDG_CONFIG_HOME")
        {
            return PathBuf::from(xdg);
        }
        self.home_dir.join(".config")
    }

    /// Resolves the platform application support / roaming config root:
    /// - macOS: `~/Library/Application Support`
    /// - Windows: `%APPDATA%` (or `~/AppData/Roaming` when sandboxed/unset)
    /// - Linux/Unix: `$XDG_CONFIG_HOME` (or `~/.config`)
    pub fn roaming_config_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home_dir.join("Library").join("Application Support")
        } else if cfg!(target_os = "windows") {
            self.env_override("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| self.home_dir.join("AppData").join("Roaming"))
        } else {
            self.xdg_config_dir()
        }
    }

    /// Default standard skills directory across Linux, macOS (`~/.agents/skills`), and Windows
    /// (`%USERPROFILE%\.agents\skills`), shared with universal-capable AI coding agents.
    pub fn universal_skills_dir(&self) -> PathBuf {
        self.home_dir.join(".agents").join("skills")
    }

    /// Default cross-agent standard workflows directory (`~/.agents/workflows` on Unix/macOS and
    /// `%USERPROFILE%\.agents\workflows` on Windows; overridable via `PREEN_WORKFLOWS_DIR`).
    pub fn workflows_store_dir(&self) -> PathBuf {
        if let Some(custom) = self.env_override("PREEN_WORKFLOWS_DIR") {
            return expand_tilde(&custom, &self.home_dir);
        }
        self.home_dir.join(".agents").join("workflows")
    }

    /// Dynamic live quota & cooldown ledger path (`<data_dir>/quota.json`).
    pub fn quota_json_path(&self) -> PathBuf {
        self.data_dir.join("quota.json")
    }

    /// Advisory lockfile protecting concurrent `quota.json` updates across CLI, hooks, and GUI.
    pub fn quota_lock_path(&self) -> PathBuf {
        self.data_dir.join(".preen-quota.lock")
    }

    /// Advisory lockfile protecting concurrent `preen.toml` and `state.json` registry mutations.
    pub fn registry_lock_path(&self) -> PathBuf {
        self.data_dir.join(".preen-registry.lock")
    }

    /// Rolling backup directory for standalone skill directories prior to managed takeover.
    pub fn skill_backup_dir(&self) -> PathBuf {
        self.backups_dir().join("skills")
    }

    pub fn ensure_base_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)
            .with_context(|| format!("创建配置目录失败：{}", self.config_dir.display()))?;
        fs::create_dir_all(self.skills_store_dir()).with_context(|| {
            format!(
                "创建默认技能目录失败：{}",
                self.skills_store_dir().display()
            )
        })?;
        fs::create_dir_all(self.workflows_store_dir()).with_context(|| {
            format!(
                "创建默认工作流目录失败：{}",
                self.workflows_store_dir().display()
            )
        })?;
        fs::create_dir_all(self.backups_dir())
            .with_context(|| format!("创建备份目录失败：{}", self.backups_dir().display()))?;
        Ok(())
    }

    pub fn preen_toml_path(&self) -> PathBuf {
        self.config_dir.join("preen.toml")
    }

    pub fn ui_toml_path(&self) -> PathBuf {
        self.config_dir.join("ui.toml")
    }

    /// Primary standard Skills store directory (`~/.agents/skills` on Unix/macOS and
    /// `%USERPROFILE%\.agents\skills` on Windows; overridable via `PREEN_SKILLS_DIR`).
    pub fn skills_store_dir(&self) -> PathBuf {
        if let Some(custom) = self.env_override("PREEN_SKILLS_DIR") {
            return expand_tilde(&custom, &self.home_dir);
        }
        self.universal_skills_dir()
    }

    /// Internal parked store (`~/.local/share/preen/parked-skills`) for store-backed Skills whose
    /// `universal` target (`~/.agents/skills`) has been explicitly disabled by the user.
    pub fn parked_skills_store_dir(&self) -> PathBuf {
        self.data_dir.join("parked-skills")
    }

    /// Legacy v1 Preen skills store directory (`~/.local/share/preen/skills` on Unix/macOS,
    /// `%LOCALAPPDATA%\preen\skills` on Windows) retained for seamless backward compatibility
    /// and automatic migration into `~/.agents/skills`.
    pub fn legacy_skills_store_dir(&self) -> PathBuf {
        self.data_dir.join("skills")
    }

    /// Returns `true` if `path` resides strictly inside the primary standard `~/.agents/skills`
    /// store as a real materialized directory (i.e. its canonical physical directory is inside
    /// `skills_store_dir()`, not an external symlink pointing to e.g. `~/.skillshub`).
    pub fn is_materialized_in_standard_skills_store(&self, path: &Path) -> bool {
        let store = self.skills_store_dir();
        let Ok(path_canon) = fs::canonicalize(path) else {
            return false;
        };
        let store_canon = fs::canonicalize(&store).unwrap_or(store);
        if !path_canon.starts_with(&store_canon) || path_canon == store_canon {
            return false;
        }
        // Also ensure the direct entry `<skills_store_dir>/<slug>` itself is a real directory, not a symlink
        if let Ok(rel) = path.strip_prefix(self.skills_store_dir())
            && let Some(first_comp) = rel.components().next()
        {
            let direct = self.skills_store_dir().join(first_comp.as_os_str());
            if fs::symlink_metadata(&direct).is_ok_and(|m| is_link_or_junction(&m)) {
                return false;
            }
        }
        true
    }

    /// Returns `true` if `path` resides inside the primary standard `~/.agents/skills` store,
    /// the parked store `data_dir/parked-skills`, or the legacy `data_dir/skills` store.
    pub fn is_within_managed_skills_store(&self, path: &Path) -> bool {
        for root in [
            self.skills_store_dir(),
            self.parked_skills_store_dir(),
            self.legacy_skills_store_dir(),
        ] {
            let matches_root = match (fs::canonicalize(path), fs::canonicalize(&root)) {
                (Ok(p), Ok(r)) => p.starts_with(&r) && p != r,
                _ => path.starts_with(&root) && path != root,
            };
            if matches_root {
                return true;
            }
        }
        false
    }

    pub fn state_json_path(&self) -> PathBuf {
        self.data_dir.join("state.json")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    pub fn agent_backup_dir(&self, agent: AgentId) -> PathBuf {
        self.backups_dir().join(agent.as_str())
    }

    pub fn resolve_skill_source_dir(&self, raw_path: &str) -> PathBuf {
        let trimmed = raw_path.trim();
        if trimmed.starts_with('~') {
            return expand_tilde(trimmed, &self.home_dir);
        }
        let raw_candidate = Path::new(trimmed);
        if raw_candidate.is_absolute() {
            return raw_candidate.to_path_buf();
        }

        let rel_in_store = trimmed
            .strip_prefix("skills/")
            .or_else(|| trimmed.strip_prefix("skills\\"))
            .unwrap_or(trimmed);
        let primary = join_cross_platform_rel(&self.skills_store_dir(), rel_in_store);
        let parked = join_cross_platform_rel(&self.parked_skills_store_dir(), rel_in_store);
        let legacy = join_cross_platform_rel(&self.data_dir, trimmed);
        if fs::symlink_metadata(&primary).is_ok() {
            primary
        } else if fs::symlink_metadata(&parked).is_ok() {
            parked
        } else if fs::symlink_metadata(&legacy).is_ok() {
            legacy
        } else {
            primary
        }
    }

    pub fn shorten_home(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(&self.home_dir) {
            return if rel.as_os_str().is_empty() {
                "~".to_string()
            } else {
                let normalized = rel.to_string_lossy().replace('\\', "/");
                format!("~/{normalized}")
            };
        }
        if let Ok(canon_home) = fs::canonicalize(&self.home_dir)
            && let Ok(rel) = path.strip_prefix(&canon_home)
        {
            return if rel.as_os_str().is_empty() {
                "~".to_string()
            } else {
                let normalized = rel.to_string_lossy().replace('\\', "/");
                format!("~/{normalized}")
            };
        }
        path.display().to_string()
    }
}

fn join_cross_platform_rel(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for seg in rel.split(['/', '\\']) {
        if !seg.is_empty() && seg != "." {
            out.push(seg);
        }
    }
    out
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key).ok().and_then(|v| {
        let trimmed = v.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

pub fn resolve_home_dir() -> Result<PathBuf> {
    if let Some(override_home) = non_empty_env("PREEN_HOME_DIR") {
        return Ok(PathBuf::from(override_home));
    }
    #[cfg(windows)]
    if let Some(profile) = non_empty_env("USERPROFILE") {
        return Ok(PathBuf::from(profile));
    }
    if let Some(home) = non_empty_env("HOME") {
        return Ok(PathBuf::from(home));
    }
    if let Some(profile) = non_empty_env("USERPROFILE") {
        return Ok(PathBuf::from(profile));
    }
    #[cfg(windows)]
    if let (Some(drive), Some(home_path)) = (non_empty_env("HOMEDRIVE"), non_empty_env("HOMEPATH"))
    {
        return Ok(PathBuf::from(format!("{drive}{home_path}")));
    }
    bail!("无法解析当前用户主目录（未设置 HOME 或 USERPROFILE）")
}

pub fn expand_tilde(raw: &str, home_dir: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir.to_path_buf();
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        return join_cross_platform_rel(home_dir, rest);
    }
    PathBuf::from(trimmed)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub timestamp_label: String,
    pub size_bytes: u64,
}

/// Atomically writes `content` to `target` via a same-directory temp file + `sync_all` + `rename`.
pub fn atomic_write_str(target: &Path, content: &str) -> Result<()> {
    atomic_write_str_with_mode(target, content, false)
}

/// Atomically writes sensitive configuration/ledger `content` to `target`, enforcing `0o600`
/// owner-only permissions on Unix even if an older world-readable file previously existed.
pub fn atomic_write_secret_str(target: &Path, content: &str) -> Result<()> {
    atomic_write_str_with_mode(target, content, true)
}

fn atomic_write_str_with_mode(
    target: &Path,
    content: &str,
    enforce_owner_only: bool,
) -> Result<()> {
    let parent = target.parent().context("目标文件路径缺少父目录")?;
    fs::create_dir_all(parent).with_context(|| format!("创建父目录失败：{}", parent.display()))?;

    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("preen.tmp");
    let nonce = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let tmp_path = parent.join(format!(".{file_name}.{nonce}.{}.tmp", std::process::id()));

    {
        let mut file = File::create(&tmp_path)
            .with_context(|| format!("创建临时文件失败：{}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perm = if !enforce_owner_only && target.exists() {
                fs::metadata(target)
                    .map(|m| m.permissions())
                    .unwrap_or_else(|_| fs::Permissions::from_mode(0o600))
            } else {
                fs::Permissions::from_mode(0o600)
            };
            let _ = file.set_permissions(perm);
        }
        #[cfg(not(unix))]
        let _ = enforce_owner_only;
        file.write_all(content.as_bytes())
            .with_context(|| format!("写入临时文件失败：{}", tmp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("刷盘临时文件失败：{}", tmp_path.display()))?;
    }

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("原子替换文件失败：{}", target.display()));
    }
    Ok(())
}

static BACKUP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates a rolling backup of `target` (when existing content differs) in `backup_dir` before
/// atomically writing `new_content`, pruning backups older than `max_backups`.
pub fn atomic_write_with_backup(
    target: &Path,
    new_content: &str,
    backup_dir: &Path,
    max_backups: usize,
) -> Result<Option<PathBuf>> {
    let mut created_backup = None;
    if target.exists() {
        let existing = fs::read_to_string(target).unwrap_or_default();
        if existing == new_content {
            return Ok(None);
        }
        fs::create_dir_all(backup_dir)
            .with_context(|| format!("创建备份目录失败：{}", backup_dir.display()))?;
        let base_name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config");
        let seq = BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
        let stamp = format!("{}-{seq:04}", Utc::now().format("%Y%m%d-%H%M%S-%6f"));
        let bak_path = backup_dir.join(format!("{base_name}.{stamp}.bak"));
        fs::copy(target, &bak_path)
            .with_context(|| format!("写入配置备份失败：{}", bak_path.display()))?;
        prune_backups(backup_dir, base_name, max_backups.max(1));
        created_backup = Some(bak_path);
    }

    atomic_write_str(target, new_content)?;
    Ok(created_backup)
}

fn prune_backups(backup_dir: &Path, base_name: &str, keep: usize) {
    let prefix = format!("{base_name}.");
    let Ok(entries) = fs::read_dir(backup_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".bak"))
        })
        .collect();
    files.sort();
    if files.len() > keep {
        let remove_cnt = files.len() - keep;
        for old in files.into_iter().take(remove_cnt) {
            let _ = fs::remove_file(old);
        }
    }
}

/// Lists the newest backup snapshot available for `target` inside `backup_dir`.
pub fn latest_backup_for(target: &Path, backup_dir: &Path) -> Option<BackupInfo> {
    let base_name = target.file_name()?.to_str()?;
    let prefix = format!("{base_name}.");
    let entries = fs::read_dir(backup_dir).ok()?;
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".bak"))
        })
        .collect();
    files.sort();
    let newest = files.pop()?;
    let meta = fs::metadata(&newest).ok()?;
    let raw_name = newest.file_name()?.to_str()?;
    let stamp = raw_name
        .strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix(".bak"))
        .unwrap_or(raw_name)
        .to_string();
    Some(BackupInfo {
        path: newest,
        timestamp_label: stamp,
        size_bytes: meta.len(),
    })
}

/// Restores the most recent rolling backup of `target` from `backup_dir`.
pub fn restore_latest_backup(target: &Path, backup_dir: &Path) -> Result<PathBuf> {
    let info = latest_backup_for(target, backup_dir)
        .with_context(|| format!("未找到 {} 的可用备份快照", target.display()))?;
    let content = fs::read_to_string(&info.path)
        .with_context(|| format!("读取备份快照失败：{}", info.path.display()))?;
    atomic_write_str(target, &content)?;
    Ok(info.path)
}

/// Recursively copies a skill directory while skipping VCS/OS clutter (`.git`, `.DS_Store`,
/// `Thumbs.db`), rejecting parent-traversal components, guarding against symlink cycles,
/// rejecting symlinks that escape the `src` root directory, and preserving Unix mode bits.
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    copy_dir_recursive_bounded(src, dst, src)
}

/// Recursively copies `src` to `dst` while ensuring every dereferenced symlink target stays
/// strictly inside `allowed_root` (preventing untrusted Git/local skill symlink escape attacks).
pub fn copy_dir_recursive_bounded(src: &Path, dst: &Path, allowed_root: &Path) -> Result<()> {
    if !src.is_dir() {
        bail!("源技能目录不存在：{}", src.display());
    }
    let canon_root = fs::canonicalize(allowed_root)
        .with_context(|| format!("解析安全边界目录失败：{}", allowed_root.display()))?;
    let canon_src =
        fs::canonicalize(src).with_context(|| format!("解析源技能目录失败：{}", src.display()))?;
    if !canon_src.starts_with(&canon_root) {
        bail!(
            "安全拦截：源目录越出允许根目录边界（{} 不在 {} 内）",
            src.display(),
            allowed_root.display()
        );
    }
    let mut visited = HashSet::new();
    visited.insert(canon_src);
    copy_dir_recursive_inner(src, dst, &canon_root, &mut visited)
}

fn copy_dir_recursive_inner(
    src: &Path,
    dst: &Path,
    canon_root: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Result<()> {
    if !src.is_dir() {
        bail!("源技能目录不存在：{}", src.display());
    }
    fs::create_dir_all(dst).with_context(|| format!("创建目标目录失败：{}", dst.display()))?;

    for entry_res in
        fs::read_dir(src).with_context(|| format!("读取源目录失败：{}", src.display()))?
    {
        let entry = entry_res?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(name_str.as_ref(), ".git" | ".DS_Store" | "Thumbs.db") {
            continue;
        }
        if Path::new(&name)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            bail!("检测到非法目录路径项：{name_str}");
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let sym_meta = fs::symlink_metadata(&src_path)
            .with_context(|| format!("读取文件元信息失败：{}", src_path.display()))?;

        if is_link_or_junction(&sym_meta) {
            // Safely dereference non-cyclic internal symlinks; reject symlinks escaping `canon_root`.
            let Ok(canon_target) = fs::canonicalize(&src_path) else {
                continue;
            };
            if !canon_target.starts_with(canon_root) {
                bail!(
                    "安全拦截：检测到越界符号链接 {} -> {}（超出允许根目录 {}）",
                    src_path.display(),
                    canon_target.display(),
                    canon_root.display()
                );
            }
            if canon_target.is_dir() {
                if !visited.insert(canon_target.clone()) {
                    continue;
                }
                let res = copy_dir_recursive_inner(&canon_target, &dst_path, canon_root, visited);
                visited.remove(&canon_target);
                res?;
            } else if canon_target.is_file() {
                copy_file_preserving_mode(&canon_target, &dst_path)?;
            }
        } else if sym_meta.is_dir() {
            let canon = fs::canonicalize(&src_path).ok();
            if let Some(ref c) = canon
                && !visited.insert(c.clone())
            {
                continue;
            }
            let res = copy_dir_recursive_inner(&src_path, &dst_path, canon_root, visited);
            if let Some(ref c) = canon {
                visited.remove(c);
            }
            res?;
        } else if sym_meta.is_file() {
            copy_file_preserving_mode(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn copy_file_preserving_mode(src: &Path, dst: &Path) -> Result<()> {
    fs::copy(src, dst).with_context(|| format!("复制文件失败：{}", src.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(src) {
            let mode = meta.permissions().mode() & 0o777;
            let _ = fs::set_permissions(dst, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

/// Returns `true` when `meta` describes a symbolic link or a Windows NTFS reparse point / directory
/// junction (`FILE_ATTRIBUTE_REPARSE_POINT`), ensuring unlinking never recurses into link targets.
pub fn is_link_or_junction(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Removes an existing file, directory, symlink, or Windows NTFS junction at `path` safely:
/// unlinks symlinks/junctions directly without ever traversing into their target directory.
pub fn remove_entry_no_follow(path: &Path) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if is_link_or_junction(&meta) {
        return remove_symlink_path(path);
    }
    if meta.is_dir() {
        fs::remove_dir_all(path).with_context(|| format!("移除目录失败：{}", path.display()))?;
    } else {
        fs::remove_file(path).with_context(|| format!("移除文件失败：{}", path.display()))?;
    }
    Ok(())
}

/// Resolved mount mechanism actually used when deploying a Skill into a target directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppliedMountKind {
    Symlink,
    Junction,
    #[serde(alias = "copied_dir", alias = "CopiedDir", alias = "copieddir")]
    Copy,
}

/// Checks whether `link_path` is a symlink resolving to `expected_source` (handling relative links).
pub fn symlink_points_to(link_path: &Path, expected_source: &Path) -> bool {
    let Ok(raw_target) = fs::read_link(link_path) else {
        return false;
    };
    let resolved_target = if raw_target.is_absolute() {
        raw_target
    } else if let Some(parent) = link_path.parent() {
        parent.join(raw_target)
    } else {
        raw_target
    };
    if let (Ok(a), Ok(b)) = (
        fs::canonicalize(&resolved_target),
        fs::canonicalize(expected_source),
    ) {
        return a == b;
    }
    resolved_target == expected_source
}

fn has_skill_markdown(dir: &Path) -> bool {
    if dir.join("SKILL.md").is_file() || dir.join("skill.md").is_file() {
        return true;
    }
    fs::read_dir(dir).ok().is_some_and(|entries| {
        entries.flatten().any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("skill.md"))
                && e.path().is_file()
        })
    })
}

/// Mounts `source_skill_dir` at `target_skill_path` inside an Agent's `skills/` directory
/// using symlink-first (with automatic copy fallback on Windows) or explicit copy policy.
/// Enforces strict ownership: never overwrites an existing unowned symlink or directory unless
/// `already_managed_by_preen` is `true` or the symlink already targets `source_skill_dir`, and
/// never deletes or self-symlinks when `source_skill_dir` and `target_skill_path` already resolve
/// to the same canonical directory.
pub fn mount_skill_directory(
    source_skill_dir: &Path,
    target_skill_path: &Path,
    skill_id: &str,
    policy: MountPolicy,
    already_managed_by_preen: bool,
) -> Result<AppliedMountKind> {
    validate_safe_slug(skill_id)?;
    if !has_skill_markdown(source_skill_dir) {
        bail!("技能目录缺少 SKILL.md：{}", source_skill_dir.display());
    }
    let parent = target_skill_path
        .parent()
        .context("目标技能挂载路径缺少父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("创建 Agent skills 目录失败：{}", parent.display()))?;

    // Defense-in-depth: never remove or replace `target_skill_path` when it already resolves to
    // `source_skill_dir` (e.g., an in-place adopted skill living inside the target directory).
    if let (Ok(src_canon), Ok(dst_canon)) = (
        fs::canonicalize(source_skill_dir),
        fs::canonicalize(target_skill_path),
    ) && src_canon == dst_canon
    {
        let is_symlink = fs::symlink_metadata(target_skill_path)
            .map(|m| is_link_or_junction(&m))
            .unwrap_or(false);
        return Ok(if is_symlink {
            AppliedMountKind::Symlink
        } else {
            AppliedMountKind::Copy
        });
    }

    if let Ok(meta) = fs::symlink_metadata(target_skill_path) {
        if is_link_or_junction(&meta) {
            if already_managed_by_preen || symlink_points_to(target_skill_path, source_skill_dir) {
                remove_symlink_path(target_skill_path)?;
            } else {
                bail!(
                    "目标路径已存在未托管的外部符号链接（为保护现有配置未覆盖）：{}",
                    target_skill_path.display()
                );
            }
        } else if already_managed_by_preen {
            fs::remove_dir_all(target_skill_path).with_context(|| {
                format!("移除旧的托管技能副本失败：{}", target_skill_path.display())
            })?;
        } else {
            bail!(
                "目标路径已存在外部非软链目录（为保护现有文件未覆盖）：{}",
                target_skill_path.display()
            );
        }
    }

    if policy == MountPolicy::SymlinkPreferred {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(source_skill_dir, target_skill_path).with_context(|| {
                format!(
                    "创建技能符号链接失败：{} -> {}",
                    target_skill_path.display(),
                    source_skill_dir.display()
                )
            })?;
            return Ok(AppliedMountKind::Symlink);
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(source_skill_dir, target_skill_path).is_ok() {
                return Ok(AppliedMountKind::Symlink);
            }
            // Standard Windows user accounts without Developer Mode enabled cannot create
            // `symlink_dir`, whereas NTFS Directory Junctions (`mklink /J`) require zero extra
            // privileges and keep agent skills live-linked to `%USERPROFILE%\.agents\skills`.
            if create_windows_junction(source_skill_dir, target_skill_path) {
                return Ok(AppliedMountKind::Junction);
            }
        }
    }

    // Atomic copy fallback
    let tmp_dst = parent.join(format!(".preen-copy-{skill_id}-{}.tmp", std::process::id()));
    if tmp_dst.exists() {
        let _ = fs::remove_dir_all(&tmp_dst);
    }
    copy_dir_recursive(source_skill_dir, &tmp_dst)?;
    if let Err(err) = fs::rename(&tmp_dst, target_skill_path) {
        let _ = fs::remove_dir_all(&tmp_dst);
        return Err(err)
            .with_context(|| format!("原子挂载技能目录失败：{}", target_skill_path.display()));
    }
    Ok(AppliedMountKind::Copy)
}

/// Unmounts a Preen-managed Skill from an Agent's `skills/` directory without touching unmanaged
/// directories or unowned external symlinks (`owned_by_ledger` must be `true`).
pub fn unmount_skill_directory(
    target_skill_path: &Path,
    skill_id: &str,
    owned_by_ledger: bool,
) -> Result<bool> {
    validate_safe_slug(skill_id)?;
    if !owned_by_ledger {
        return Ok(false);
    }
    let Ok(meta) = fs::symlink_metadata(target_skill_path) else {
        return Ok(false);
    };
    if is_link_or_junction(&meta) {
        remove_symlink_path(target_skill_path)?;
        return Ok(true);
    }
    if meta.is_dir() {
        fs::remove_dir_all(target_skill_path).with_context(|| {
            format!("移除托管技能副本目录失败：{}", target_skill_path.display())
        })?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(windows)]
fn create_windows_junction(source_dir: &Path, target_link: &Path) -> bool {
    let mut cmd = std::process::Command::new("cmd");
    configure_hidden_process(&mut cmd);
    cmd.arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(target_link)
        .arg(source_dir)
        .output()
        .is_ok_and(|out| out.status.success() && fs::symlink_metadata(target_link).is_ok())
}

fn remove_symlink_path(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        if fs::remove_dir(path).is_ok() {
            return Ok(());
        }
    }
    fs::remove_file(path)
        .or_else(|_| fs::remove_dir(path))
        .with_context(|| format!("移除符号链接失败：{}", path.display()))
}

/// Guard returned by [`acquire_exclusive_file_lock`]. Supports same-thread re-entrant acquisition
/// (so nested calls such as `with_locked_registry_and_ledger` -> `execute_auto_configure` ->
/// `config.save` never self-deadlock on the same `.lock` path) while maintaining full OS-level
/// `File::lock()` mutual exclusion across threads and processes.
pub struct ExclusiveFileLockGuard {
    key: PathBuf,
    _file: Option<File>,
}

thread_local! {
    static HELD_EXCLUSIVE_LOCKS: std::cell::RefCell<std::collections::HashMap<PathBuf, usize>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

impl Drop for ExclusiveFileLockGuard {
    fn drop(&mut self) {
        let key = self.key.clone();
        HELD_EXCLUSIVE_LOCKS.with(|held| {
            let mut map = held.borrow_mut();
            if let Some(depth) = map.get_mut(&key) {
                if *depth > 1 {
                    *depth -= 1;
                } else {
                    map.remove(&key);
                }
            }
        });
    }
}

/// Acquires a re-entrant exclusive cross-process advisory file lock on `lock_path`, creating
/// parent directories if needed. Dropping the returned [`ExclusiveFileLockGuard`] releases the
/// lock automatically once the outermost guard on the current thread is dropped.
pub fn acquire_exclusive_file_lock(lock_path: &Path) -> Result<ExclusiveFileLockGuard> {
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建锁文件父目录失败：{}", parent.display()))?;
    }
    let key = fs::canonicalize(lock_path).unwrap_or_else(|_| lock_path.to_path_buf());
    let already_held = HELD_EXCLUSIVE_LOCKS.with(|held| {
        let mut map = held.borrow_mut();
        if let Some(depth) = map.get_mut(&key) {
            *depth += 1;
            true
        } else {
            false
        }
    });
    if already_held {
        return Ok(ExclusiveFileLockGuard { key, _file: None });
    }

    let lock_file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .with_context(|| format!("打开并发锁文件失败：{}", lock_path.display()))?;
    let canon_key = fs::canonicalize(lock_path).unwrap_or(key);
    lock_file
        .lock()
        .with_context(|| format!("获取并发排他锁失败：{}", lock_path.display()))?;
    HELD_EXCLUSIVE_LOCKS.with(|held| {
        held.borrow_mut().insert(canon_key.clone(), 1);
    });
    Ok(ExclusiveFileLockGuard {
        key: canon_key,
        _file: Some(lock_file),
    })
}

/// Places `cmd` into its own isolated process group on Unix (`setpgid(0, 0)`) so timeout/cleanup
/// can terminate wrapper binaries (`npx`, `uvx`, `sh -c`) together with all descendant processes.
pub fn configure_isolated_process_group(cmd: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
    }
}

/// Safely terminates `child` and all descendant processes in its process group / tree without
/// `unsafe` FFI, preventing orphaned grandchildren from holding stdio pipes open forever.
pub fn kill_process_tree_safe(child: &mut std::process::Child) {
    let pid = child.id();
    #[cfg(unix)]
    {
        if pid > 1 {
            let neg_pgid = format!("-{pid}");
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &neg_pgid])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
    #[cfg(windows)]
    {
        if pid > 0 {
            let mut tk = std::process::Command::new("taskkill");
            configure_hidden_process(&mut tk);
            let _ = tk
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Runs `cmd` with a bounded `timeout`, draining stdout and stderr concurrently on background
/// threads so large pipe outputs never deadlock, and killing/reaping the entire process group on timeout.
pub fn run_command_with_timeout(
    mut cmd: std::process::Command,
    timeout: std::time::Duration,
    context_label: &str,
) -> Result<std::process::Output> {
    use std::io::Read as _;
    use std::process::{ExitStatus, Output, Stdio};
    use std::time::{Duration, Instant};

    configure_isolated_process_group(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("启动子进程失败：{context_label}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    // Pipe EOF normally coincides with exit. Wake immediately, retaining a
    // bounded fallback for inherited descriptors or early stream closure.
    let (wake, events) = std::sync::mpsc::channel();
    let stdout_wake = wake.clone();
    let out_reader = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut p) = stdout_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = stdout_wake.send(());
        buf
    });
    let err_reader = std::thread::spawn(move || -> Vec<u8> {
        let mut buf = Vec::new();
        if let Some(mut p) = stderr_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = wake.send(());
        buf
    });

    let mut backoff = Duration::from_millis(1);
    let start = Instant::now();
    let status: ExitStatus = loop {
        if let Some(st) = child
            .try_wait()
            .with_context(|| format!("等待子进程状态失败：{context_label}"))?
        {
            break st;
        }
        if start.elapsed() >= timeout {
            kill_process_tree_safe(&mut child);
            let _ = out_reader.join();
            let _ = err_reader.join();
            bail!(
                "{context_label} 执行超时（>{}s），已安全终止进程树",
                timeout.as_secs()
            );
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) =
            events.recv_timeout(remaining.min(Duration::from_millis(250)))
        {
            std::thread::sleep(backoff.min(remaining));
            backoff = (backoff * 2).min(Duration::from_millis(25));
        }
    };

    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Suppresses transient `conhost.exe` / `cmd.exe` black console windows on Windows when Preen's
/// GUI spawns background probes, package managers (`npm.cmd`, `bun.exe`, `winget.exe`), or Git.
pub fn configure_hidden_process(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{thread, time::Duration};
    use tempfile::TempDir;

    #[cfg(unix)]
    #[test]
    fn command_wait_preserves_exit_output_and_timeout_after_early_eof() {
        let run = |script: &str, limit| {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", script]);
            run_command_with_timeout(cmd, limit, "gate")
        };
        let out = run("printf out; printf err >&2; exit 7", Duration::from_secs(2)).unwrap();
        assert_eq!(out.status.code(), Some(7));
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");
        let err = run("exec 1>&- 2>&-; exec sleep 5", Duration::from_millis(50)).unwrap_err();
        assert!(err.to_string().contains("超时"));
    }

    #[test]
    fn safe_slug_rejects_traversal_and_separators() {
        assert!(validate_safe_slug("rust-gpui_craft.v1").is_ok());
        assert!(validate_safe_slug("").is_err());
        assert!(validate_safe_slug("..").is_err());
        assert!(validate_safe_slug("../escape").is_err());
        assert!(validate_safe_slug("a/b").is_err());
        assert!(validate_safe_slug("a\\b").is_err());
    }

    #[test]
    fn safe_mcp_key_allows_real_world_names_and_rejects_control_or_traversal() {
        assert!(validate_safe_mcp_key("@anthropic/mcp").is_ok());
        assert!(validate_safe_mcp_key("Context 7").is_ok());
        assert!(validate_safe_mcp_key("github:mcp-server").is_ok());
        assert!(validate_safe_mcp_key("").is_err());
        assert!(validate_safe_mcp_key("..").is_err());
        assert!(validate_safe_mcp_key("foo/../bar").is_err());
        assert!(validate_safe_mcp_key("bad\\slash").is_err());
        assert!(validate_safe_mcp_key("bad\nline").is_err());
    }

    #[test]
    fn rolling_backup_prunes_old_snapshots_and_restores_latest() {
        let tmp = TempDir::new().expect("tempdir");
        let target = tmp.path().join("settings.json");
        let backups = tmp.path().join("backups");

        atomic_write_with_backup(&target, "{\"v\":1}\n", &backups, 2).unwrap();
        assert!(latest_backup_for(&target, &backups).is_none());

        atomic_write_with_backup(&target, "{\"v\":2}\n", &backups, 2).unwrap();
        thread::sleep(Duration::from_millis(5));
        atomic_write_with_backup(&target, "{\"v\":3}\n", &backups, 2).unwrap();
        thread::sleep(Duration::from_millis(5));
        atomic_write_with_backup(&target, "{\"v\":4}\n", &backups, 2).unwrap();

        let count = fs::read_dir(&backups).unwrap().count();
        assert_eq!(count, 2);

        restore_latest_backup(&target, &backups).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\"v\":3}\n");
    }

    #[cfg(unix)]
    #[test]
    fn mount_and_unmount_guard_external_unowned_symlinks() {
        let tmp = TempDir::new().expect("tempdir");
        let store_skill = tmp.path().join("store/my-skill");
        let ext_skill = tmp.path().join("external/my-skill");
        let target_dir = tmp.path().join("agent/skills");
        fs::create_dir_all(&store_skill).unwrap();
        fs::create_dir_all(&ext_skill).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(store_skill.join("SKILL.md"), "# Store").unwrap();
        fs::write(ext_skill.join("SKILL.md"), "# External").unwrap();

        let target_link = target_dir.join("my-skill");
        std::os::unix::fs::symlink(&ext_skill, &target_link).unwrap();

        // Unowned external symlink must NOT be overwritten or unmounted
        assert!(
            mount_skill_directory(
                &store_skill,
                &target_link,
                "my-skill",
                MountPolicy::SymlinkPreferred,
                false,
            )
            .is_err()
        );
        assert!(!unmount_skill_directory(&target_link, "my-skill", false).unwrap());
        assert!(fs::symlink_metadata(&target_link).is_ok());

        // Explicitly managed takeover succeeds
        let kind = mount_skill_directory(
            &store_skill,
            &target_link,
            "my-skill",
            MountPolicy::SymlinkPreferred,
            true,
        )
        .unwrap();
        assert_eq!(kind, AppliedMountKind::Symlink);
        assert!(symlink_points_to(&target_link, &store_skill));
        assert!(unmount_skill_directory(&target_link, "my-skill", true).unwrap());
        assert!(fs::symlink_metadata(&target_link).is_err());
    }

    #[test]
    fn mount_skill_directory_prevents_self_mount_deletion_and_accepts_lowercase_skill_md() {
        let tmp = TempDir::new().expect("tempdir");
        let inplace_dir = tmp.path().join("agents/skills/lowercase-skill");
        fs::create_dir_all(&inplace_dir).unwrap();
        let md_path = inplace_dir.join("skill.md");
        fs::write(&md_path, "---\nname: lowercase-skill\n---\n# Keep me\n").unwrap();

        // Mounting a directory onto itself must be a safe no-op, never deleting source files
        let kind = mount_skill_directory(
            &inplace_dir,
            &inplace_dir,
            "lowercase-skill",
            MountPolicy::SymlinkPreferred,
            true,
        )
        .unwrap();
        assert_eq!(kind, AppliedMountKind::Copy);
        assert!(md_path.is_file());
        assert!(
            !fs::symlink_metadata(&inplace_dir)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // Lowercase `skill.md` mounts cleanly into another target directory
        let other_target = tmp.path().join("claude/skills/lowercase-skill");
        let mounted_kind = mount_skill_directory(
            &inplace_dir,
            &other_target,
            "lowercase-skill",
            MountPolicy::SymlinkPreferred,
            false,
        )
        .unwrap();
        assert!(matches!(
            mounted_kind,
            AppliedMountKind::Symlink | AppliedMountKind::Copy
        ));
        assert!(other_target.join("skill.md").is_file());
    }

    #[test]
    fn default_skills_store_is_dot_agents_skills_with_cross_platform_resolution_and_legacy_fallback()
     {
        let tmp = TempDir::new().expect("tempdir");
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // 1. Default standard store is `<home>/.agents/skills` across all OSes
        assert_eq!(
            paths.skills_store_dir(),
            paths.home_dir.join(".agents").join("skills")
        );
        assert_eq!(paths.skills_store_dir(), paths.universal_skills_dir());
        assert_eq!(
            paths.shorten_home(&paths.skills_store_dir()),
            "~/.agents/skills"
        );

        // 2. Both Unix `~/...` and Windows `~\...` expand cleanly to native OS path segments
        assert_eq!(
            expand_tilde("~/.agents/skills/demo", &paths.home_dir),
            paths.home_dir.join(".agents").join("skills").join("demo")
        );
        assert_eq!(
            expand_tilde(r"~\.agents\skills\demo", &paths.home_dir),
            paths.home_dir.join(".agents").join("skills").join("demo")
        );

        // 3. Relative `skills/<id>` resolves to `<home>/.agents/skills/<id>` by default,
        //    and falls back to legacy `<data_dir>/skills/<id>` if only the legacy directory exists
        assert_eq!(
            paths.resolve_skill_source_dir("skills/brand-new"),
            paths
                .home_dir
                .join(".agents")
                .join("skills")
                .join("brand-new")
        );
        let legacy_only = paths.legacy_skills_store_dir().join("old-skill");
        fs::create_dir_all(&legacy_only).unwrap();
        fs::write(legacy_only.join("SKILL.md"), "# Old\n").unwrap();
        assert_eq!(
            paths.resolve_skill_source_dir("skills/old-skill"),
            legacy_only
        );
        assert!(paths.is_within_managed_skills_store(&legacy_only));

        let promoted = paths.skills_store_dir().join("old-skill");
        fs::create_dir_all(&promoted).unwrap();
        fs::write(promoted.join("SKILL.md"), "# Promoted\n").unwrap();
        assert_eq!(paths.resolve_skill_source_dir("skills/old-skill"), promoted);
        assert!(paths.is_within_managed_skills_store(&promoted));
    }
}
