//! Cross-platform storage paths, rolling-backup atomic file replacement, directory symlink/copy
//! mounting, and `#![forbid(unsafe_code)]` single-instance lock (`File::try_lock` + loopback wake).

use std::{
    env,
    fs::{self, File},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::core::model::{AgentId, MountPolicy};

/// Validates a single path segment (Skill ID or MCP Server key) to prevent path traversal.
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

/// Resolves canonical config, data, and user-home directories for Preen.
#[derive(Clone, Debug)]
pub struct PreenPaths {
    pub home_dir: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl PreenPaths {
    pub fn resolve() -> Result<Self> {
        let home_dir = resolve_home_dir()?;

        let config_dir = if let Some(override_dir) = non_empty_env("PREEN_CONFIG_DIR") {
            PathBuf::from(override_dir)
        } else if cfg!(target_os = "windows") {
            non_empty_env("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir.join("AppData").join("Roaming"))
                .join("preen")
        } else if cfg!(target_os = "macos") {
            non_empty_env("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir.join(".config"))
                .join("preen")
        } else {
            non_empty_env("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir.join(".config"))
                .join("preen")
        };

        let data_dir = if let Some(override_dir) = non_empty_env("PREEN_DATA_DIR") {
            PathBuf::from(override_dir)
        } else if cfg!(target_os = "windows") {
            non_empty_env("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir.join("AppData").join("Local"))
                .join("preen")
        } else if cfg!(target_os = "macos") {
            non_empty_env("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir.join(".local").join("share"))
                .join("preen")
        } else {
            non_empty_env("XDG_DATA_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir.join(".local").join("share"))
                .join("preen")
        };

        Ok(Self {
            home_dir,
            config_dir,
            data_dir,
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
        }
    }

    pub fn ensure_base_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.config_dir)
            .with_context(|| format!("创建配置目录失败：{}", self.config_dir.display()))?;
        fs::create_dir_all(self.skills_store_dir())
            .with_context(|| format!("创建技能仓库目录失败：{}", self.skills_store_dir().display()))?;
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

    pub fn skills_store_dir(&self) -> PathBuf {
        self.data_dir.join("skills")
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
        let candidate = expand_tilde(raw_path, &self.home_dir);
        if candidate.is_absolute() {
            candidate
        } else {
            self.data_dir.join(candidate)
        }
    }

    pub fn shorten_home(&self, path: &Path) -> String {
        if let Ok(rel) = path.strip_prefix(&self.home_dir) {
            if rel.as_os_str().is_empty() {
                "~".to_string()
            } else {
                format!("~/{}", rel.display())
            }
        } else {
            path.display().to_string()
        }
    }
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
    if let Some(home) = non_empty_env("HOME") {
        return Ok(PathBuf::from(home));
    }
    if let Some(profile) = non_empty_env("USERPROFILE") {
        return Ok(PathBuf::from(profile));
    }
    bail!("无法解析当前用户主目录（未设置 HOME 或 USERPROFILE）")
}

pub fn expand_tilde(raw: &str, home_dir: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        return home_dir.to_path_buf();
    }
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        return home_dir.join(rest);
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
    let parent = target
        .parent()
        .context("目标文件路径缺少父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("创建父目录失败：{}", parent.display()))?;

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
            let perm = if target.exists() {
                fs::metadata(target)
                    .map(|m| m.permissions())
                    .unwrap_or_else(|_| fs::Permissions::from_mode(0o600))
            } else {
                fs::Permissions::from_mode(0o600)
            };
            let _ = file.set_permissions(perm);
        }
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
        let stamp = Utc::now().format("%Y%m%d-%H%M%S-%3f").to_string();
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

/// Recursively copies a skill directory while rejecting parent-traversal components and broken loops.
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    if !src.is_dir() {
        bail!("源技能目录不存在：{}", src.display());
    }
    fs::create_dir_all(dst)
        .with_context(|| format!("创建目标目录失败：{}", dst.display()))?;

    for entry_res in fs::read_dir(src)
        .with_context(|| format!("读取源目录失败：{}", src.display()))?
    {
        let entry = entry_res?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" {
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
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)
                .with_context(|| format!("复制文件失败：{}", src_path.display()))?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppliedMountKind {
    Symlink,
    CopiedDir,
}

/// Mounts `source_skill_dir` at `target_skill_path` inside an Agent's `skills/` directory
/// using symlink-first (with automatic copy fallback on Windows) or explicit copy policy.
pub fn mount_skill_directory(
    source_skill_dir: &Path,
    target_skill_path: &Path,
    skill_id: &str,
    policy: MountPolicy,
    already_managed_by_preen: bool,
) -> Result<AppliedMountKind> {
    validate_safe_slug(skill_id)?;
    if !source_skill_dir.join("SKILL.md").is_file() {
        bail!(
            "技能目录缺少 SKILL.md：{}",
            source_skill_dir.display()
        );
    }
    let parent = target_skill_path
        .parent()
        .context("目标技能挂载路径缺少父目录")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("创建 Agent skills 目录失败：{}", parent.display()))?;

    if let Ok(meta) = fs::symlink_metadata(target_skill_path) {
        if meta.file_type().is_symlink() {
            remove_symlink_path(target_skill_path)?;
        } else if already_managed_by_preen {
            fs::remove_dir_all(target_skill_path).with_context(|| {
                format!(
                    "移除旧的托管技能副本失败：{}",
                    target_skill_path.display()
                )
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
        }
    }

    // Atomic copy fallback
    let tmp_dst = parent.join(format!(
        ".preen-copy-{skill_id}-{}.tmp",
        std::process::id()
    ));
    if tmp_dst.exists() {
        let _ = fs::remove_dir_all(&tmp_dst);
    }
    copy_dir_recursive(source_skill_dir, &tmp_dst)?;
    if let Err(err) = fs::rename(&tmp_dst, target_skill_path) {
        let _ = fs::remove_dir_all(&tmp_dst);
        return Err(err).with_context(|| {
            format!("原子挂载技能目录失败：{}", target_skill_path.display())
        });
    }
    Ok(AppliedMountKind::CopiedDir)
}

/// Unmounts a Preen-managed Skill from an Agent's `skills/` directory without touching unmanaged dirs.
pub fn unmount_skill_directory(
    target_skill_path: &Path,
    skill_id: &str,
    owned_by_ledger: bool,
) -> Result<bool> {
    validate_safe_slug(skill_id)?;
    let Ok(meta) = fs::symlink_metadata(target_skill_path) else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() {
        remove_symlink_path(target_skill_path)?;
        return Ok(true);
    }
    if owned_by_ledger && meta.is_dir() {
        fs::remove_dir_all(target_skill_path).with_context(|| {
            format!(
                "移除托管技能副本目录失败：{}",
                target_skill_path.display()
            )
        })?;
        return Ok(true);
    }
    Ok(false)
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

/// Safe cross-platform single-instance lock + loopback wakeup listener for the Preen desktop GUI.
pub struct SingleInstanceGuard {
    _lock_file: File,
    wake_addr_path: PathBuf,
    stop_flag: Arc<AtomicBool>,
}

impl SingleInstanceGuard {
    /// Attempts to acquire the per-user GUI lock. If another Preen GUI instance holds the lock,
    /// sends a wakeup signal to bring its window to the front and returns `Ok(None)`.
    pub fn acquire_or_wake(
        data_dir: &Path,
        wake_flag: Arc<AtomicBool>,
    ) -> Result<Option<Self>> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("创建运行时目录失败：{}", data_dir.display()))?;
        let lock_path = data_dir.join(".preen-gui.lock");
        let wake_addr_path = data_dir.join(".preen-gui.wake");

        let lock_file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("打开单实例锁文件失败：{}", lock_path.display()))?;

        if lock_file.try_lock().is_err() {
            let _ = try_send_wake(&wake_addr_path);
            return Ok(None);
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        if let Ok(listener) = TcpListener::bind("127.0.0.1:0")
            && let Ok(local_addr) = listener.local_addr()
        {
            let _ = listener.set_nonblocking(true);
            let _ = atomic_write_str(&wake_addr_path, &local_addr.to_string());
            let stop_bg = Arc::clone(&stop_flag);
            thread::Builder::new()
                .name("preen-gui-wake".into())
                .spawn(move || {
                    while !stop_bg.load(Ordering::Relaxed) {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let mut buf = [0u8; 16];
                                let _ = stream.read(&mut buf);
                                wake_flag.store(true, Ordering::SeqCst);
                            }
                            Err(_) => thread::sleep(Duration::from_millis(90)),
                        }
                    }
                })
                .ok();
        }

        Ok(Some(Self {
            _lock_file: lock_file,
            wake_addr_path,
            stop_flag,
        }))
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = fs::remove_file(&self.wake_addr_path);
    }
}

fn try_send_wake(wake_addr_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(wake_addr_path) else {
        return false;
    };
    let Ok(addr) = raw.trim().parse() else {
        return false;
    };
    if let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(200)) {
        let _ = stream.write_all(b"WAKE\n");
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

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
}
