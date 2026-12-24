//! Native verification snapshot domain model, read-only capture, immutable event recording,
//! diff comparison, and separated outcome/freshness evaluation.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::core::flow_tasks::{
    AdvisoryEnvelope, Completeness, Diagnostic, FLOW_TASKS_SCHEMA_VERSION,
};
use crate::platform::validate_safe_slug;

/// Reuse of the shared sidecar advisory envelope.
pub type SnapshotEnvelope<T> = AdvisoryEnvelope<T>;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn diag(code: &str, scope: impl Into<String>, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        scope: scope.into(),
        message: message.into(),
        suggestion: None,
    }
}

fn normalize_path_str(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    s
}

fn path_matches_prefix_or_exact(path: &str, prefix: &str) -> bool {
    let p = normalize_path_str(path);
    let r = normalize_path_str(prefix);
    if r.is_empty() || r == "." {
        return true;
    }
    p == r || p.starts_with(&format!("{r}/"))
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    let mut memo = HashMap::new();
    fn inner(
        p: &[char],
        t: &[char],
        memo: &mut HashMap<(usize, usize), bool>,
        pi: usize,
        ti: usize,
    ) -> bool {
        if let Some(v) = memo.get(&(pi, ti)) {
            return *v;
        }
        let res = if pi == p.len() {
            ti == t.len()
        } else if p[pi] == '*' {
            inner(p, t, memo, pi + 1, ti) || (ti < t.len() && inner(p, t, memo, pi, ti + 1))
        } else if ti < t.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            inner(p, t, memo, pi + 1, ti + 1)
        } else {
            false
        };
        memo.insert((pi, ti), res);
        res
    }
    inner(&pat, &txt, &mut memo, 0, 0)
}

fn rule_matches(path: &str, rule: &str) -> bool {
    let r = rule.trim().trim_start_matches("./").trim_end_matches('/');
    if r.is_empty() {
        return false;
    }
    let p = normalize_path_str(path);
    if r.contains('*') || r.contains('?') {
        if glob_match(r, &p) {
            return true;
        }
        if !r.contains('/')
            && let Some(base) = p.rsplit('/').next()
        {
            return glob_match(r, base);
        }
        return false;
    }
    p == r || p.starts_with(&format!("{r}/")) || path.starts_with(&format!("{r}/"))
}

fn is_excluded(path: &str, excludes: &[String]) -> bool {
    excludes.iter().any(|r| rule_matches(path, r))
}

fn is_included(path: &str, includes: &[String]) -> bool {
    includes.is_empty() || includes.iter().any(|r| rule_matches(path, r))
}

fn effective_excludes(extra: &[String]) -> Vec<String> {
    let mut set = BTreeSet::new();
    set.insert(".git".to_string());
    set.insert(".preen".to_string());
    for r in extra {
        if !r.trim().is_empty() {
            set.insert(r.clone());
        }
    }
    set.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Enums and configuration types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapturePoint {
    Baseline,
    Integrated,
    VerifyBefore,
    VerifyAfter,
    Final,
}

impl CapturePoint {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Integrated => "integrated",
            Self::VerifyBefore => "verify_before",
            Self::VerifyAfter => "verify_after",
            Self::Final => "final",
        }
    }
}

impl FromStr for CapturePoint {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "baseline" => Ok(Self::Baseline),
            "integrated" => Ok(Self::Integrated),
            "verify_before" => Ok(Self::VerifyBefore),
            "verify_after" => Ok(Self::VerifyAfter),
            "final" => Ok(Self::Final),
            other => bail!("非法采集点：`{other}`"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootKind {
    Git,
    Directory,
    ManifestRef,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Symlink,
    Deleted,
    Submodule,
}

impl EntryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Symlink => "symlink",
            Self::Deleted => "deleted",
            Self::Submodule => "submodule",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyOutcome {
    Passed,
    Failed,
    Unknown,
    NotRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyFreshness {
    Current,
    Stale,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanLimits {
    pub max_file_bytes: u64,
    pub max_files: usize,
    pub max_total_bytes: u64,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 64 * 1024 * 1024,
            max_files: 20_000,
            max_total_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureOptions {
    pub point: CapturePoint,
    pub root_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    pub scope_version: String,
    #[serde(default)]
    pub include_rules: Vec<String>,
    #[serde(default)]
    pub exclude_rules: Vec<String>,
    #[serde(default)]
    pub limits: ScanLimits,
    #[serde(default)]
    pub manifest_ref: Option<String>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self {
            point: CapturePoint::Baseline,
            root_id: "default".into(),
            workspace_id: None,
            snapshot_id: None,
            scope_version: "v1".into(),
            include_rules: Vec::new(),
            exclude_rules: vec![".git".into(), ".preen".into()],
            limits: ScanLimits::default(),
            manifest_ref: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub path: String,
    pub kind: EntryKind,
    #[serde(default)]
    pub mode: Option<u32>,
    #[serde(default)]
    pub worktree_sha256: Option<String>,
    #[serde(default)]
    pub symlink_target: Option<String>,
    #[serde(default)]
    pub index_mode: Option<String>,
    #[serde(default)]
    pub index_oid: Option<String>,
    #[serde(default)]
    pub deleted_state: Option<String>,
    pub head_dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmoduleInfo {
    pub path: String,
    pub index_oid: String,
    pub covered: bool,
    #[serde(default)]
    pub gap_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotGap {
    pub code: String,
    #[serde(default)]
    pub path: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotCoverage {
    pub included_files: usize,
    pub included_symlinks: usize,
    pub excluded_count: usize,
    pub deleted_count: usize,
    pub submodule_count: usize,
    pub total_bytes_hashed: u64,
    pub exclude_rules_applied: Vec<String>,
    pub include_rules_applied: Vec<String>,
    pub uncovered_notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub schema_version: String,
    pub snapshot_id: String,
    pub point: CapturePoint,
    pub root_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    pub root_kind: RootKind,
    pub scope_version: String,
    pub include_rules: Vec<String>,
    pub exclude_rules: Vec<String>,
    pub scan_started_at: String,
    pub scan_ended_at: String,
    pub changed_during_scan: Vec<String>,
    pub gaps: Vec<SnapshotGap>,
    #[serde(default)]
    pub head: Option<String>,
    pub entries: Vec<ManifestEntry>,
    pub submodules: Vec<SubmoduleInfo>,
    pub manifest_digest: String,
    #[serde(default)]
    pub manifest_ref: Option<String>,
    pub coverage: SnapshotCoverage,
}

// ---------------------------------------------------------------------------
// Deterministic length-prefixed manifest digest
// ---------------------------------------------------------------------------

fn push_lp(buf: &mut Vec<u8>, s: &str) {
    buf.extend_from_slice(format!("{}:", s.len()).as_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(b';');
}

pub fn compute_manifest_digest(
    root_id: &str,
    scope_version: &str,
    head: Option<&str>,
    entries: &[ManifestEntry],
) -> String {
    let mut sorted: Vec<&ManifestEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    let mut buf = Vec::new();
    push_lp(&mut buf, root_id);
    push_lp(&mut buf, scope_version);
    push_lp(&mut buf, head.unwrap_or(""));
    for e in sorted {
        push_lp(&mut buf, &e.path);
        push_lp(&mut buf, e.kind.as_str());
        let mode_s = e.mode.map(|m| format!("{m:o}")).unwrap_or_default();
        push_lp(&mut buf, &mode_s);
        push_lp(&mut buf, e.worktree_sha256.as_deref().unwrap_or(""));
        push_lp(&mut buf, e.symlink_target.as_deref().unwrap_or(""));
        push_lp(&mut buf, e.index_mode.as_deref().unwrap_or(""));
        push_lp(&mut buf, e.index_oid.as_deref().unwrap_or(""));
        push_lp(&mut buf, e.deleted_state.as_deref().unwrap_or(""));
    }
    sha256_hex_bytes(&buf)
}

// ---------------------------------------------------------------------------
// Read-only capture
// ---------------------------------------------------------------------------

fn git_cmd(root: &Path, args: &[&str]) -> io::Result<std::process::Output> {
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C");
    cmd.output()
}

enum GitRootProbe {
    Git,
    NotGit,
    Error(String),
}

fn probe_git_root(root: &Path) -> GitRootProbe {
    let has_dot_git = fs::symlink_metadata(root.join(".git")).is_ok();
    let looks_like_git = fs::symlink_metadata(root.join(".git"))
        .map(|m| m.is_file())
        .unwrap_or(false)
        || root.join(".git").join("HEAD").exists();
    let out = match git_cmd(root, &["rev-parse", "--show-toplevel"]) {
        Ok(o) => o,
        Err(e) => {
            if !has_dot_git && e.kind() == io::ErrorKind::NotFound {
                return GitRootProbe::NotGit;
            }
            return GitRootProbe::Error(format!("git rev-parse --show-toplevel 启动失败：{e}"));
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !looks_like_git && stderr.to_ascii_lowercase().contains("not a git repository") {
            return GitRootProbe::NotGit;
        }
        return GitRootProbe::Error(format!(
            "git rev-parse --show-toplevel 失败（退出码 {:?}）：{stderr}",
            out.status.code()
        ));
    }
    let top = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if top.is_empty() {
        return if has_dot_git {
            GitRootProbe::Error("检测到 .git 但 git rev-parse --show-toplevel 返回为空".to_string())
        } else {
            GitRootProbe::NotGit
        };
    }
    match (fs::canonicalize(top), fs::canonicalize(root)) {
        (Ok(a), Ok(b)) if a == b => GitRootProbe::Git,
        (Ok(_), Ok(_)) if has_dot_git => GitRootProbe::Error(
            "检测到 .git 但 git rev-parse --show-toplevel 与根目录不一致".to_string(),
        ),
        (Ok(_), Ok(_)) => GitRootProbe::NotGit,
        (Err(e), _) | (_, Err(e)) => {
            GitRootProbe::Error(format!("git rev-parse --show-toplevel 路径规范化失败：{e}"))
        }
    }
}

fn run_git_checked(
    root: &Path,
    args: &[&str],
    acc: &mut CaptureAcc,
) -> Option<std::process::Output> {
    match git_cmd(root, args) {
        Ok(out) if out.status.success() => Some(out),
        Ok(out) => {
            acc.add_gap(
                "git_command_error",
                None,
                format!(
                    "git {} 失败（退出码 {:?}）：{}",
                    args.join(" "),
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            );
            None
        }
        Err(e) => {
            acc.add_gap(
                "git_command_error",
                None,
                format!("git {} 启动/执行失败：{e}", args.join(" ")),
            );
            None
        }
    }
}

#[cfg(unix)]
fn file_mode(meta: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.mode() & 0o7777)
}

#[cfg(not(unix))]
fn file_mode(_meta: &fs::Metadata) -> Option<u32> {
    None
}

fn meta_fingerprint(meta: &fs::Metadata) -> (u64, i64, u32, bool, bool, bool) {
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(-1);
    (
        meta.len(),
        mtime,
        file_mode(meta).unwrap_or(0),
        meta.is_file(),
        meta.file_type().is_symlink(),
        meta.is_dir(),
    )
}

fn hash_file_streaming(path: &Path) -> io::Result<(String, u64)> {
    let mut f = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total += n as u64;
            }
            Err(e) => return Err(e),
        }
    }
    Ok((hex_lower(&hasher.finalize()), total))
}

struct CaptureAcc {
    entries: Vec<ManifestEntry>,
    submodules: Vec<SubmoduleInfo>,
    gaps: Vec<SnapshotGap>,
    changed_during_scan: Vec<String>,
    diagnostics: Vec<Diagnostic>,
    included_files: usize,
    included_symlinks: usize,
    excluded_count: usize,
    total_bytes_hashed: u64,
    files_hashed_count: usize,
}

impl CaptureAcc {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            submodules: Vec::new(),
            gaps: Vec::new(),
            changed_during_scan: Vec::new(),
            diagnostics: Vec::new(),
            included_files: 0,
            included_symlinks: 0,
            excluded_count: 0,
            total_bytes_hashed: 0,
            files_hashed_count: 0,
        }
    }

    fn add_gap(&mut self, code: &str, path: Option<String>, message: String) {
        self.gaps.push(SnapshotGap {
            code: code.to_string(),
            path: path.clone(),
            message: message.clone(),
        });
        self.diagnostics.push(diag(
            code,
            path.unwrap_or_else(|| "snapshot".to_string()),
            message,
        ));
    }

    fn process_worktree_path(
        &mut self,
        full: &Path,
        rel: &str,
        opts: &CaptureOptions,
        idx_info: Option<(&str, &str)>, // (index_mode, index_oid)
        head_dirty: bool,
        force_file_fields: bool,
    ) {
        let meta = match fs::symlink_metadata(full) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if force_file_fields || idx_info.is_some() {
                    self.entries.push(ManifestEntry {
                        path: rel.to_string(),
                        kind: EntryKind::Deleted,
                        mode: None,
                        worktree_sha256: None,
                        symlink_target: None,
                        index_mode: idx_info.map(|(m, _)| m.to_string()),
                        index_oid: idx_info.map(|(_, o)| o.to_string()),
                        deleted_state: Some("worktree_deleted".to_string()),
                        head_dirty: true,
                    });
                }
                return;
            }
            Err(e) => {
                self.add_gap(
                    "read_error",
                    Some(rel.to_string()),
                    format!("读取工作树元数据失败：{e}"),
                );
                return;
            }
        };

        if meta.file_type().is_symlink() {
            let target = fs::read_link(full)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let dirty = head_dirty || idx_info.map(|(m, _)| m != "120000").unwrap_or(true);
            self.included_symlinks += 1;
            self.entries.push(ManifestEntry {
                path: rel.to_string(),
                kind: EntryKind::Symlink,
                mode: file_mode(&meta),
                worktree_sha256: None,
                symlink_target: Some(target),
                index_mode: idx_info.map(|(m, _)| m.to_string()),
                index_oid: idx_info.map(|(_, o)| o.to_string()),
                deleted_state: None,
                head_dirty: dirty,
            });
            return;
        }

        if !meta.is_file() {
            // Directories (e.g. empty dir or special non-file) are not file entries.
            return;
        }

        let len = meta.len();
        let mut skip_reason: Option<(&str, String)> = None;
        if len > opts.limits.max_file_bytes {
            skip_reason = Some((
                "file_too_large",
                format!(
                    "文件大小 {len} 超过单文件上限 {}",
                    opts.limits.max_file_bytes
                ),
            ));
        } else if self.files_hashed_count >= opts.limits.max_files {
            skip_reason = Some((
                "budget_files_exceeded",
                format!("文件数量达到上限 {}", opts.limits.max_files),
            ));
        } else if self.total_bytes_hashed.saturating_add(len) > opts.limits.max_total_bytes {
            skip_reason = Some((
                "budget_bytes_exceeded",
                format!("总哈希字节数将超过上限 {}", opts.limits.max_total_bytes),
            ));
        }

        if let Some((code, msg)) = skip_reason {
            self.add_gap(code, Some(rel.to_string()), msg);
            self.included_files += 1;
            self.entries.push(ManifestEntry {
                path: rel.to_string(),
                kind: EntryKind::File,
                mode: file_mode(&meta),
                worktree_sha256: None,
                symlink_target: None,
                index_mode: idx_info.map(|(m, _)| m.to_string()),
                index_oid: idx_info.map(|(_, o)| o.to_string()),
                deleted_state: None,
                head_dirty,
            });
            return;
        }

        let before_fp = meta_fingerprint(&meta);
        let read_res = hash_file_streaming(full);
        let after_meta = fs::symlink_metadata(full);
        let changed = match (&read_res, &after_meta) {
            (Ok((_, bytes)), Ok(m2)) => meta_fingerprint(m2) != before_fp || *bytes != len,
            _ => true,
        };

        match read_res {
            Ok((digest, bytes)) if !changed => {
                self.included_files += 1;
                self.files_hashed_count += 1;
                self.total_bytes_hashed += bytes;
                self.entries.push(ManifestEntry {
                    path: rel.to_string(),
                    kind: EntryKind::File,
                    mode: file_mode(&meta),
                    worktree_sha256: Some(digest),
                    symlink_target: None,
                    index_mode: idx_info.map(|(m, _)| m.to_string()),
                    index_oid: idx_info.map(|(_, o)| o.to_string()),
                    deleted_state: None,
                    head_dirty,
                });
            }
            Ok(_) | Err(_) => {
                let enoent = matches!(&read_res, Err(e) if e.kind() == io::ErrorKind::NotFound)
                    || matches!(&after_meta, Err(e) if e.kind() == io::ErrorKind::NotFound);
                if enoent {
                    self.changed_during_scan.push(rel.to_string());
                    self.add_gap(
                        "changed_during_scan",
                        Some(rel.to_string()),
                        "读取过程中文件被删除".to_string(),
                    );
                    self.entries.push(ManifestEntry {
                        path: rel.to_string(),
                        kind: EntryKind::Deleted,
                        mode: None,
                        worktree_sha256: None,
                        symlink_target: None,
                        index_mode: idx_info.map(|(m, _)| m.to_string()),
                        index_oid: idx_info.map(|(_, o)| o.to_string()),
                        deleted_state: Some("worktree_deleted".to_string()),
                        head_dirty: true,
                    });
                } else if matches!(&read_res, Err(e) if e.kind() != io::ErrorKind::NotFound) {
                    let msg = match &read_res {
                        Err(e) => e.to_string(),
                        Ok(_) => String::new(),
                    };
                    self.add_gap(
                        "read_error",
                        Some(rel.to_string()),
                        format!("读取文件失败：{msg}"),
                    );
                } else {
                    self.changed_during_scan.push(rel.to_string());
                    self.add_gap(
                        "changed_during_scan",
                        Some(rel.to_string()),
                        "读取前后文件元数据或长度发生变化".to_string(),
                    );
                    self.included_files += 1;
                    self.entries.push(ManifestEntry {
                        path: rel.to_string(),
                        kind: EntryKind::File,
                        mode: file_mode(&meta),
                        worktree_sha256: read_res.ok().map(|(d, _)| d),
                        symlink_target: None,
                        index_mode: idx_info.map(|(m, _)| m.to_string()),
                        index_oid: idx_info.map(|(_, o)| o.to_string()),
                        deleted_state: None,
                        head_dirty: true,
                    });
                }
            }
        }
    }
}

pub fn capture_snapshot(
    root: &Path,
    opts: &CaptureOptions,
) -> Result<(SnapshotManifest, Completeness, Vec<Diagnostic>)> {
    let scan_started_at = now_rfc3339();
    let snapshot_id = opts.snapshot_id.clone().unwrap_or_else(|| {
        let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        format!("snap-{nanos}-{seq}")
    });
    let exclude_rules = effective_excludes(&opts.exclude_rules);

    if let Some(r) = &opts.manifest_ref {
        let coverage = SnapshotCoverage {
            included_files: 0,
            included_symlinks: 0,
            excluded_count: 0,
            deleted_count: 0,
            submodule_count: 0,
            total_bytes_hashed: 0,
            exclude_rules_applied: exclude_rules.clone(),
            include_rules_applied: opts.include_rules.clone(),
            uncovered_notes: vec!["提交外部清单引用，未扫描本地可变目录".to_string()],
        };
        let base_digest = compute_manifest_digest(&opts.root_id, &opts.scope_version, None, &[]);
        let mut buf = Vec::new();
        push_lp(&mut buf, &base_digest);
        push_lp(&mut buf, r);
        let manifest_digest = sha256_hex_bytes(&buf);
        let manifest = SnapshotManifest {
            schema_version: FLOW_TASKS_SCHEMA_VERSION.to_string(),
            snapshot_id,
            point: opts.point,
            root_id: opts.root_id.clone(),
            workspace_id: opts.workspace_id.clone(),
            root_kind: RootKind::ManifestRef,
            scope_version: opts.scope_version.clone(),
            include_rules: opts.include_rules.clone(),
            exclude_rules,
            scan_started_at,
            scan_ended_at: now_rfc3339(),
            changed_during_scan: Vec::new(),
            gaps: Vec::new(),
            head: None,
            entries: Vec::new(),
            submodules: Vec::new(),
            manifest_digest,
            manifest_ref: Some(r.clone()),
            coverage,
        };
        return Ok((manifest, Completeness::Complete, Vec::new()));
    }

    if !root.is_dir() {
        bail!("采集根目录不存在或不是目录：{}", root.display());
    }

    let mut acc = CaptureAcc::new();
    let mut head: Option<String> = None;
    let root_kind;

    let root_probe = probe_git_root(root);
    let is_git = match root_probe {
        GitRootProbe::Git => true,
        GitRootProbe::NotGit => false,
        GitRootProbe::Error(msg) => {
            acc.add_gap("git_command_error", None, msg);
            false
        }
    };

    if is_git {
        root_kind = RootKind::Git;
        match git_cmd(root, &["rev-parse", "--verify", "-q", "HEAD"]) {
            Ok(out) if out.status.success() => {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    head = Some(s);
                }
            }
            Ok(out) if out.status.code() == Some(1) && out.stderr.is_empty() => {
                head = None;
            }
            Ok(out) => {
                acc.add_gap(
                    "git_command_error",
                    None,
                    format!(
                        "git rev-parse --verify -q HEAD 失败（退出码 {:?}）：{}",
                        out.status.code(),
                        String::from_utf8_lossy(&out.stderr).trim()
                    ),
                );
            }
            Err(e) => {
                acc.add_gap(
                    "git_command_error",
                    None,
                    format!("git rev-parse --verify -q HEAD 启动/执行失败：{e}"),
                );
            }
        }

        struct IdxEntry {
            mode: String,
            oid: String,
            unmerged: bool,
        }
        let mut index_map: BTreeMap<String, IdxEntry> = BTreeMap::new();
        if let Some(out) = run_git_checked(root, &["ls-files", "--stage", "-z"], &mut acc) {
            for raw in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
                let line = match std::str::from_utf8(raw) {
                    Ok(s) => s,
                    Err(_) => {
                        acc.add_gap(
                            "non_utf8_path",
                            None,
                            format!(
                                "检测到非 UTF-8 路径字节（hex={}），跳过以避免有损折叠碰撞",
                                hex_lower(raw)
                            ),
                        );
                        continue;
                    }
                };
                let Some((meta, path)) = line.split_once('\t') else {
                    continue;
                };
                let parts: Vec<&str> = meta.split_whitespace().collect();
                if parts.len() < 3 {
                    continue;
                }
                let stage = parts[2];
                let entry = index_map.entry(path.to_string()).or_insert(IdxEntry {
                    mode: parts[0].to_string(),
                    oid: parts[1].to_string(),
                    unmerged: stage != "0",
                });
                if stage != "0" {
                    entry.unmerged = true;
                }
            }
        }

        let mut head_dirty_set: HashSet<String> = HashSet::new();
        let mut index_deleted_paths: HashSet<String> = HashSet::new();
        if head.is_some()
            && let Some(out) = run_git_checked(
                root,
                &["diff-index", "--cached", "--name-status", "-z", "HEAD"],
                &mut acc,
            )
        {
            let tokens: Vec<&[u8]> = out.stdout.split(|b| *b == 0).collect();
            let mut i = 0;
            while i < tokens.len() {
                if tokens[i].is_empty() {
                    i += 1;
                    continue;
                }
                let status = String::from_utf8_lossy(tokens[i]).into_owned();
                i += 1;
                if status.starts_with('R') || status.starts_with('C') {
                    for _ in 0..2 {
                        if i < tokens.len() && !tokens[i].is_empty() {
                            match std::str::from_utf8(tokens[i]) {
                                Ok(p) => {
                                    head_dirty_set.insert(p.to_string());
                                }
                                Err(_) => {
                                    acc.add_gap(
                                            "non_utf8_path",
                                            None,
                                            format!(
                                                "检测到非 UTF-8 路径字节（hex={}），跳过以避免有损折叠碰撞",
                                                hex_lower(tokens[i])
                                            ),
                                        );
                                }
                            }
                            i += 1;
                        }
                    }
                    continue;
                }
                if i < tokens.len() && !tokens[i].is_empty() {
                    match std::str::from_utf8(tokens[i]) {
                        Ok(p_str) => {
                            let p = p_str.to_string();
                            if status.starts_with('D') && !index_map.contains_key(&p) {
                                index_deleted_paths.insert(p.clone());
                            }
                            head_dirty_set.insert(p);
                        }
                        Err(_) => {
                            acc.add_gap(
                                "non_utf8_path",
                                None,
                                format!(
                                    "检测到非 UTF-8 路径字节（hex={}），跳过以避免有损折叠碰撞",
                                    hex_lower(tokens[i])
                                ),
                            );
                        }
                    }
                    i += 1;
                }
            }
        }

        let mut worktree_modified_set: HashSet<String> = HashSet::new();
        if let Some(out) = run_git_checked(root, &["diff-files", "--name-only", "-z"], &mut acc) {
            for raw in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
                match std::str::from_utf8(raw) {
                    Ok(p) => {
                        worktree_modified_set.insert(p.to_string());
                    }
                    Err(_) => {
                        acc.add_gap(
                            "non_utf8_path",
                            None,
                            format!(
                                "检测到非 UTF-8 路径字节（hex={}），跳过以避免有损折叠碰撞",
                                hex_lower(raw)
                            ),
                        );
                    }
                }
            }
        }

        let mut untracked: Vec<String> = Vec::new();
        if let Some(out) = run_git_checked(
            root,
            &["ls-files", "--others", "--exclude-standard", "-z"],
            &mut acc,
        ) {
            for raw in out.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
                match std::str::from_utf8(raw) {
                    Ok(p) => untracked.push(p.to_string()),
                    Err(_) => {
                        acc.add_gap(
                            "non_utf8_path",
                            None,
                            format!(
                                "检测到非 UTF-8 路径字节（hex={}），跳过以避免有损折叠碰撞",
                                hex_lower(raw)
                            ),
                        );
                    }
                }
            }
        }

        let mut all_paths: BTreeSet<String> = BTreeSet::new();
        for p in index_map.keys() {
            all_paths.insert(p.clone());
        }
        for p in index_deleted_paths.iter() {
            all_paths.insert(p.clone());
        }
        for p in &untracked {
            all_paths.insert(p.clone());
        }

        for rel in all_paths {
            if is_excluded(&rel, &exclude_rules) || !is_included(&rel, &opts.include_rules) {
                acc.excluded_count += 1;
                continue;
            }
            let full = root.join(&rel);
            if index_deleted_paths.contains(&rel) {
                acc.entries.push(ManifestEntry {
                    path: rel.clone(),
                    kind: EntryKind::Deleted,
                    mode: None,
                    worktree_sha256: None,
                    symlink_target: None,
                    index_mode: None,
                    index_oid: None,
                    deleted_state: Some("index_deleted".to_string()),
                    head_dirty: true,
                });
                continue;
            }
            let idx_opt = index_map.get(&rel);
            if let Some(idx) = idx_opt {
                if idx.mode == "160000" {
                    acc.submodules.push(SubmoduleInfo {
                        path: rel.clone(),
                        index_oid: idx.oid.clone(),
                        covered: false,
                        gap_reason: Some("子模块工作区未展开扫描".to_string()),
                    });
                    acc.add_gap(
                        "submodule_uncovered",
                        Some(rel.clone()),
                        "子模块工作区未展开扫描".to_string(),
                    );
                    acc.entries.push(ManifestEntry {
                        path: rel.clone(),
                        kind: EntryKind::Submodule,
                        mode: None,
                        worktree_sha256: None,
                        symlink_target: None,
                        index_mode: Some(idx.mode.clone()),
                        index_oid: Some(idx.oid.clone()),
                        deleted_state: None,
                        head_dirty: true,
                    });
                    continue;
                }
                if idx.unmerged {
                    acc.add_gap(
                        "index_unmerged",
                        Some(rel.clone()),
                        "索引存在未解决的多 stage 冲突条目".to_string(),
                    );
                }
            }
            let mut dirty = head.is_none()
                || head_dirty_set.contains(&rel)
                || worktree_modified_set.contains(&rel)
                || untracked.contains(&rel)
                || idx_opt.is_none();
            if let Ok(m) = fs::symlink_metadata(&full)
                && m.file_type().is_symlink()
                && idx_opt.map(|i| i.mode.as_str() != "120000").unwrap_or(true)
            {
                dirty = true;
            }
            let idx_pair = idx_opt.map(|i| (i.mode.as_str(), i.oid.as_str()));
            acc.process_worktree_path(&full, &rel, opts, idx_pair, dirty, true);
        }
    } else {
        root_kind = RootKind::Directory;
        let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
        while let Some((dir_full, dir_rel)) = stack.pop() {
            let rd = match fs::read_dir(&dir_full) {
                Ok(rd) => rd,
                Err(e) => {
                    let scope = if dir_rel.is_empty() {
                        ".".to_string()
                    } else {
                        dir_rel.clone()
                    };
                    acc.add_gap("read_error", Some(scope), format!("读取目录失败：{e}"));
                    continue;
                }
            };
            let mut children: Vec<(PathBuf, String, String)> = Vec::new();
            for item in rd {
                match item {
                    Ok(ent) => {
                        let os_name = ent.file_name();
                        let Some(name_str) = os_name.to_str() else {
                            acc.add_gap(
                                "non_utf8_path",
                                Some(dir_rel.clone()),
                                format!(
                                    "检测到非 UTF-8 文件名（hex={}），跳过以避免有损折叠碰撞",
                                    hex_lower(os_name.as_encoded_bytes())
                                ),
                            );
                            continue;
                        };
                        let name = name_str.to_string();
                        let rel = if dir_rel.is_empty() {
                            name.clone()
                        } else {
                            format!("{dir_rel}/{name}")
                        };
                        children.push((ent.path(), rel, name));
                    }
                    Err(e) => {
                        acc.add_gap(
                            "read_error",
                            Some(dir_rel.clone()),
                            format!("读取目录项失败：{e}"),
                        );
                    }
                }
            }
            children.sort_by(|a, b| a.1.as_bytes().cmp(b.1.as_bytes()));
            // Push in reverse so traversal pops smallest first; final entries are sorted anyway.
            for (full, rel, name) in children.into_iter().rev() {
                if name == ".git" || name == ".preen" || is_excluded(&rel, &exclude_rules) {
                    acc.excluded_count += 1;
                    continue;
                }
                let meta = match fs::symlink_metadata(&full) {
                    Ok(m) => m,
                    Err(e) => {
                        acc.add_gap(
                            "read_error",
                            Some(rel.clone()),
                            format!("读取路径元数据失败：{e}"),
                        );
                        continue;
                    }
                };
                if meta.file_type().is_symlink() {
                    if is_included(&rel, &opts.include_rules) {
                        acc.process_worktree_path(&full, &rel, opts, None, false, false);
                    } else {
                        acc.excluded_count += 1;
                    }
                    continue;
                }
                if meta.is_dir() {
                    stack.push((full, rel));
                    continue;
                }
                if !is_included(&rel, &opts.include_rules) {
                    acc.excluded_count += 1;
                    continue;
                }
                acc.process_worktree_path(&full, &rel, opts, None, false, true);
            }
        }
    }

    acc.entries
        .sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    acc.changed_during_scan.sort();
    acc.changed_during_scan.dedup();
    let completeness = if !acc.gaps.is_empty() || !acc.changed_during_scan.is_empty() {
        Completeness::Partial
    } else {
        Completeness::Complete
    };
    let manifest_digest = compute_manifest_digest(
        &opts.root_id,
        &opts.scope_version,
        head.as_deref(),
        &acc.entries,
    );
    let deleted_count = acc
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::Deleted)
        .count();
    let coverage = SnapshotCoverage {
        included_files: acc.included_files,
        included_symlinks: acc.included_symlinks,
        excluded_count: acc.excluded_count,
        deleted_count,
        submodule_count: acc.submodules.len(),
        total_bytes_hashed: acc.total_bytes_hashed,
        exclude_rules_applied: exclude_rules.clone(),
        include_rules_applied: opts.include_rules.clone(),
        uncovered_notes: Vec::new(),
    };
    let manifest = SnapshotManifest {
        schema_version: FLOW_TASKS_SCHEMA_VERSION.to_string(),
        snapshot_id,
        point: opts.point,
        root_id: opts.root_id.clone(),
        workspace_id: opts.workspace_id.clone(),
        root_kind,
        scope_version: opts.scope_version.clone(),
        include_rules: opts.include_rules.clone(),
        exclude_rules,
        scan_started_at,
        scan_ended_at: now_rfc3339(),
        changed_during_scan: acc.changed_during_scan,
        gaps: acc.gaps,
        head,
        entries: acc.entries,
        submodules: acc.submodules,
        manifest_digest,
        manifest_ref: None,
        coverage,
    };
    Ok((manifest, completeness, acc.diagnostics))
}

// ---------------------------------------------------------------------------
// Persistence of snapshots
// ---------------------------------------------------------------------------

fn write_temp_sync(dir: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or(0);
    let tmp = dir.join(format!(".tmp.{}.{nanos}.{seq}.json", std::process::id()));
    let mut f =
        fs::File::create(&tmp).with_context(|| format!("创建临时文件失败：{}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(tmp)
}

pub fn save_snapshot(cwd: &Path, run_id: &str, snapshot: &SnapshotManifest) -> Result<PathBuf> {
    let run_slug = validate_safe_slug(run_id)?;
    let snap_slug = validate_safe_slug(&snapshot.snapshot_id)?;
    let dir = cwd
        .join(".preen")
        .join("flow")
        .join("runs")
        .join(run_slug)
        .join("snapshots");
    fs::create_dir_all(&dir)?;
    let content = serde_json::to_vec_pretty(snapshot)?;
    let tmp = write_temp_sync(&dir, &content)?;
    let target = dir.join(format!("{snap_slug}.json"));
    match fs::rename(&tmp, &target) {
        Ok(()) => Ok(target),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e).context("原子发布快照失败")
        }
    }
}

pub fn load_snapshot(
    cwd: Option<&Path>,
    run_id: Option<&str>,
    id_or_path: &str,
) -> Result<SnapshotManifest> {
    let p = Path::new(id_or_path);
    let raw = if p.is_file() {
        fs::read_to_string(p).with_context(|| format!("读取快照文件失败：{}", p.display()))?
    } else {
        let cwd = cwd.context("按快照 ID 读取时必须提供 cwd")?;
        let run_id = run_id.context("按快照 ID 读取时必须提供 run_id")?;
        let run_slug = validate_safe_slug(run_id)?;
        let snap_slug = validate_safe_slug(id_or_path)?;
        let path = cwd
            .join(".preen")
            .join("flow")
            .join("runs")
            .join(run_slug)
            .join("snapshots")
            .join(format!("{snap_slug}.json"));
        fs::read_to_string(&path).with_context(|| format!("读取快照失败：{}", path.display()))?
    };
    Ok(serde_json::from_str(&raw)?)
}

pub fn load_all_run_snapshots(
    cwd: &Path,
    run_id: &str,
) -> (BTreeMap<String, SnapshotManifest>, Vec<Diagnostic>) {
    let mut map = BTreeMap::new();
    let mut diags = Vec::new();
    let Ok(slug) = validate_safe_slug(run_id) else {
        diags.push(diag("invalid_run_id", run_id, "run_id 不合法"));
        return (map, diags);
    };
    let dir = cwd
        .join(".preen")
        .join("flow")
        .join("runs")
        .join(slug)
        .join("snapshots");
    let Ok(rd) = fs::read_dir(&dir) else {
        return (map, diags);
    };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp.") || name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        match fs::read_to_string(ent.path()) {
            Ok(raw) => match serde_json::from_str::<SnapshotManifest>(&raw) {
                Ok(snap) => {
                    map.insert(snap.snapshot_id.clone(), snap);
                }
                Err(e) => diags.push(diag(
                    "snapshot_parse_error",
                    name,
                    format!("快照解析失败：{e}"),
                )),
            },
            Err(e) => diags.push(diag(
                "snapshot_read_error",
                name,
                format!("快照读取失败：{e}"),
            )),
        }
    }
    (map, diags)
}

// ---------------------------------------------------------------------------
// Immutable snapshot / verification events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotEvent {
    pub schema_version: String,
    pub run_id: String,
    pub source_id: String,
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_seq: Option<u64>,
    pub kind: String,
    pub occurred_at: String,
    pub recorded_at: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotRecordOutcome {
    Recorded {
        path: PathBuf,
        key: String,
    },
    Deduplicated {
        path: PathBuf,
        key: String,
    },
    Conflict {
        path: PathBuf,
        key: String,
        reason: String,
    },
}

const SNAPSHOT_EVENT_KINDS: [&str; 3] = ["snapshot.captured", "verify.started", "verify.finished"];
const SENSITIVE_KEYS: [&str; 9] = [
    "env",
    "environment",
    "raw_output",
    "transcript",
    "secret",
    "token",
    "password",
    "api_key",
    "secrets",
];

pub fn find_sensitive_key(v: &Value) -> Option<String> {
    match v {
        Value::Object(map) => {
            for (k, val) in map {
                if SENSITIVE_KEYS.contains(&k.to_ascii_lowercase().as_str()) {
                    return Some(k.clone());
                }
                if let Some(found) = find_sensitive_key(val) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(find_sensitive_key),
        _ => None,
    }
}

pub fn record_snapshot_event(cwd: &Path, event: &SnapshotEvent) -> Result<SnapshotRecordOutcome> {
    let run_slug = validate_safe_slug(&event.run_id)?;
    if event.source_id.trim().is_empty() || event.event_id.trim().is_empty() {
        bail!("source_id 与 event_id 不能为空");
    }
    if !SNAPSHOT_EVENT_KINDS.contains(&event.kind.as_str()) {
        bail!("非法事件 kind：`{}`", event.kind);
    }
    if event.schema_version != FLOW_TASKS_SCHEMA_VERSION {
        bail!("不支持的 schema_version：`{}`", event.schema_version);
    }
    if let Some(k) = find_sensitive_key(&event.payload) {
        bail!("事件 payload 包含禁止落盘的敏感/冗余字段：`{k}`");
    }

    let dir = cwd
        .join(".preen")
        .join("flow")
        .join("runs")
        .join(run_slug)
        .join("events");
    fs::create_dir_all(&dir)?;
    let key = sha256_hex_bytes(format!("{}\0{}", event.source_id, event.event_id).as_bytes());
    let target = dir.join(format!("{key}.json"));
    let mut to_write = event.clone();
    if to_write.recorded_at.trim().is_empty() {
        to_write.recorded_at = now_rfc3339();
    }
    let content = serde_json::to_vec_pretty(&to_write)?;
    let tmp = write_temp_sync(&dir, &content)?;

    let classify = |raw: &str| -> SnapshotRecordOutcome {
        let mut old_val: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
        if let Some(obj) = old_val.as_object_mut() {
            obj.remove("recorded_at");
        }
        let mut new_val = serde_json::to_value(&to_write).unwrap_or(Value::Null);
        if let Some(obj) = new_val.as_object_mut() {
            obj.remove("recorded_at");
        }
        if old_val == new_val {
            SnapshotRecordOutcome::Deduplicated {
                path: target.clone(),
                key: key.clone(),
            }
        } else {
            SnapshotRecordOutcome::Conflict {
                path: target.clone(),
                key: key.clone(),
                reason: "event_conflict：同一 source_id + event_id 内容不一致，保留原件"
                    .to_string(),
            }
        }
    };

    match fs::hard_link(&tmp, &target) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(SnapshotRecordOutcome::Recorded { path: target, key })
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            let existing = fs::read_to_string(&target)?;
            Ok(classify(&existing))
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e).context("原子不覆盖发布事件失败")
        }
    }
}

pub fn load_snapshot_events(cwd: &Path, run_id: &str) -> (Vec<SnapshotEvent>, Vec<Diagnostic>) {
    let mut events = Vec::new();
    let mut diags = Vec::new();
    let Ok(slug) = validate_safe_slug(run_id) else {
        diags.push(diag("invalid_run_id", run_id, "run_id 不合法"));
        return (events, diags);
    };
    let dir = cwd
        .join(".preen")
        .join("flow")
        .join("runs")
        .join(slug)
        .join("events");
    let Ok(rd) = fs::read_dir(&dir) else {
        return (events, diags);
    };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp.") || name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(ent.path()) else {
            diags.push(diag("event_read_error", name, "无法读取事件文件"));
            continue;
        };
        match serde_json::from_str::<SnapshotEvent>(&raw) {
            Ok(ev) => {
                if !SNAPSHOT_EVENT_KINDS.contains(&ev.kind.as_str()) {
                    continue;
                }
                if ev.schema_version != FLOW_TASKS_SCHEMA_VERSION {
                    diags.push(diag(
                        "unsupported_schema_version",
                        &name,
                        format!("不支持的事件版本：{}", ev.schema_version),
                    ));
                    continue;
                }
                events.push(ev);
            }
            Err(e) => diags.push(diag(
                "event_parse_error",
                name,
                format!("事件解析失败：{e}"),
            )),
        }
    }
    events.sort_by(|a, b| {
        (
            &a.source_id,
            a.source_seq.unwrap_or(0),
            &a.occurred_at,
            &a.event_id,
        )
            .cmp(&(
                &b.source_id,
                b.source_seq.unwrap_or(0),
                &b.occurred_at,
                &b.event_id,
            ))
    });
    (events, diags)
}

// ---------------------------------------------------------------------------
// Diff comparison
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffItem {
    pub path: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceImpact {
    pub verification_id: String,
    pub affected_paths: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotDiff {
    pub root_id: String,
    pub from_snapshot_id: String,
    pub to_snapshot_id: String,
    pub added: Vec<String>,
    pub deleted: Vec<String>,
    pub modified: Vec<DiffItem>,
    pub mode_changed: Vec<String>,
    pub incomparable: Vec<DiffItem>,
    pub baseline_dirty: Vec<String>,
    pub net_changes: Vec<String>,
    pub outside_write_set: Vec<String>,
    pub evidence_impact: Vec<EvidenceImpact>,
    pub author_note: String,
    pub point_consistency_note: String,
}

fn is_present(e: &ManifestEntry) -> bool {
    e.kind != EntryKind::Deleted
}

fn entry_map(snap: &SnapshotManifest) -> BTreeMap<&str, &ManifestEntry> {
    snap.entries.iter().map(|e| (e.path.as_str(), e)).collect()
}

struct RawChanges {
    added: Vec<String>,
    deleted: Vec<String>,
    modified: Vec<DiffItem>,
    mode_changed: Vec<String>,
}

fn compare_entries(from: &SnapshotManifest, to: &SnapshotManifest) -> RawChanges {
    let fm = entry_map(from);
    let tm = entry_map(to);
    let keys: BTreeSet<&str> = fm.keys().chain(tm.keys()).copied().collect();
    let mut out = RawChanges {
        added: Vec::new(),
        deleted: Vec::new(),
        modified: Vec::new(),
        mode_changed: Vec::new(),
    };
    for k in keys {
        let a = fm.get(k).copied().filter(|e| is_present(e));
        let b = tm.get(k).copied().filter(|e| is_present(e));
        match (a, b) {
            (None, Some(_)) => out.added.push(k.to_string()),
            (Some(_), None) => out.deleted.push(k.to_string()),
            (Some(x), Some(y)) => {
                let mut reasons = Vec::new();
                if x.kind != y.kind {
                    reasons.push("kind");
                }
                let hashes_comparable = !(x.kind == EntryKind::File && y.kind == EntryKind::File)
                    || (x.worktree_sha256.is_some() && y.worktree_sha256.is_some());
                if hashes_comparable && x.worktree_sha256 != y.worktree_sha256 {
                    reasons.push("worktree_sha256");
                }
                if x.symlink_target != y.symlink_target {
                    reasons.push("symlink_target");
                }
                if x.index_oid != y.index_oid {
                    reasons.push("index_oid");
                }
                if x.deleted_state != y.deleted_state {
                    reasons.push("deleted_state");
                }
                if !reasons.is_empty() {
                    out.modified.push(DiffItem {
                        path: k.to_string(),
                        detail: format!("变更字段：{}", reasons.join(", ")),
                    });
                } else if x.mode != y.mode || x.index_mode != y.index_mode {
                    out.mode_changed.push(k.to_string());
                }
            }
            (None, None) => {}
        }
    }
    out
}

fn changed_path_union(c: &RawChanges) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in &c.added {
        set.insert(p.clone());
    }
    for p in &c.deleted {
        set.insert(p.clone());
    }
    for d in &c.modified {
        set.insert(d.path.clone());
    }
    for p in &c.mode_changed {
        set.insert(p.clone());
    }
    set.into_iter().collect()
}

fn paths_for_evidences(
    root_id: &str,
    changed: &[String],
    evidences: &[VerificationEvidence],
) -> Vec<EvidenceImpact> {
    let mut impacts = Vec::new();
    for ev in evidences.iter().filter(|e| e.root_id == root_id) {
        match &ev.input_paths {
            Some(inputs) => {
                let affected: Vec<String> = changed
                    .iter()
                    .filter(|p| {
                        p.as_str() == "<manifest_ref>"
                            || inputs.iter().any(|ip| path_matches_prefix_or_exact(p, ip))
                    })
                    .cloned()
                    .collect();
                if !affected.is_empty() {
                    impacts.push(EvidenceImpact {
                        verification_id: ev.verification_id.clone(),
                        affected_paths: affected,
                        reason: "变更路径命中该验证声明的 input_paths 映射".to_string(),
                    });
                }
            }
            None => {
                if !changed.is_empty() {
                    impacts.push(EvidenceImpact {
                        verification_id: ev.verification_id.clone(),
                        affected_paths: changed.to_vec(),
                        reason: "未提供 input_paths 映射，建议扩大复核范围".to_string(),
                    });
                }
            }
        }
    }
    impacts
}

pub fn diff_snapshots(
    from: &SnapshotManifest,
    to: &SnapshotManifest,
    baseline: Option<&SnapshotManifest>,
    write_set: Option<&[String]>,
    evidences: &[VerificationEvidence],
) -> (SnapshotDiff, Completeness, Vec<Diagnostic>) {
    let mut diags = Vec::new();
    let mut partial = false;
    let mut incomparable: Vec<DiffItem> = Vec::new();
    let notes_author = "不从 diff 推断作者；baseline_dirty 与 net_changes 分列。".to_string();
    let notes_point = "内容一致仅代表采集点一致，不能证明采集间隔内未发生瞬时改动。".to_string();

    let mut result = SnapshotDiff {
        root_id: from.root_id.clone(),
        from_snapshot_id: from.snapshot_id.clone(),
        to_snapshot_id: to.snapshot_id.clone(),
        added: Vec::new(),
        deleted: Vec::new(),
        modified: Vec::new(),
        mode_changed: Vec::new(),
        incomparable: Vec::new(),
        baseline_dirty: Vec::new(),
        net_changes: Vec::new(),
        outside_write_set: Vec::new(),
        evidence_impact: Vec::new(),
        author_note: notes_author,
        point_consistency_note: notes_point,
    };

    if !snaps_scope_comparable(from, to) {
        let detail = format!(
            "快照范围不一致：from=(root={},workspace={:?},scope={},kind={:?}) to=(root={},workspace={:?},scope={},kind={:?})",
            from.root_id,
            from.workspace_id,
            from.scope_version,
            from.root_kind,
            to.root_id,
            to.workspace_id,
            to.scope_version,
            to.root_kind,
        );
        incomparable.push(DiffItem {
            path: "*".to_string(),
            detail: detail.clone(),
        });
        diags.push(diag("incomparable_scope", &from.root_id, detail));
        result.incomparable = incomparable;
        return (result, Completeness::Partial, diags);
    }

    for (label, snap) in [("from", from), ("to", to)] {
        for g in &snap.gaps {
            incomparable.push(DiffItem {
                path: g.path.clone().unwrap_or_else(|| "*".to_string()),
                detail: format!("{label} 快照存在采集缺口 {}：{}", g.code, g.message),
            });
        }
        for p in &snap.changed_during_scan {
            incomparable.push(DiffItem {
                path: p.clone(),
                detail: format!("{label} 快照在采集期间发生变动"),
            });
        }
        for e in &snap.entries {
            if e.kind == EntryKind::File && is_present(e) && e.worktree_sha256.is_none() {
                incomparable.push(DiffItem {
                    path: e.path.clone(),
                    detail: format!("{label} 普通文件缺少 worktree_sha256，无法比较内容"),
                });
            }
        }
    }
    let mut inc_set = BTreeSet::new();
    incomparable.retain(|item| {
        let key = format!("{}\0{}", item.path, item.detail);
        inc_set.insert(key)
    });
    if !incomparable.is_empty() {
        partial = true;
        diags.push(diag(
            "incomparable_entries",
            &from.root_id,
            format!(
                "存在 {} 条不可比项（缺口、扫描期变动或缺少哈希）",
                incomparable.len()
            ),
        ));
    }

    let (uncertain_paths, has_global_gap) = incomparable_paths_for_pair(from, to);
    let mut c = compare_entries(from, to);
    if !uncertain_paths.is_empty() || has_global_gap {
        c.added
            .retain(|p| !has_global_gap && !uncertain_paths.contains(p));
        c.deleted
            .retain(|p| !has_global_gap && !uncertain_paths.contains(p));
        c.modified
            .retain(|d| !has_global_gap && !uncertain_paths.contains(&d.path));
        c.mode_changed
            .retain(|p| !has_global_gap && !uncertain_paths.contains(p));
    }
    let manifest_ref_changed = from.manifest_ref != to.manifest_ref
        || ((from.root_kind == RootKind::ManifestRef || to.root_kind == RootKind::ManifestRef)
            && from.manifest_digest != to.manifest_digest);
    if manifest_ref_changed && from.root_kind == to.root_kind {
        c.modified.push(DiffItem {
            path: "<manifest_ref>".into(),
            detail: format!(
                "manifest_ref 变更：{:?} -> {:?}",
                from.manifest_ref, to.manifest_ref
            ),
        });
        c.modified.sort_by(|a, b| a.path.cmp(&b.path));
    }
    let from_to_changed = changed_path_union(&c);
    result.added = c.added;
    result.deleted = c.deleted;
    result.modified = c.modified;
    result.mode_changed = c.mode_changed;
    result.incomparable = incomparable;

    let effective_changes = if let Some(base) = baseline {
        if !snaps_scope_comparable(base, to) {
            partial = true;
            let detail = format!(
                "baseline 与 to 快照范围不一致：baseline=(root={},workspace={:?},scope={},kind={:?}) to=(root={},workspace={:?},scope={},kind={:?})",
                base.root_id,
                base.workspace_id,
                base.scope_version,
                base.root_kind,
                to.root_id,
                to.workspace_id,
                to.scope_version,
                to.root_kind,
            );
            result.incomparable.push(DiffItem {
                path: "*".to_string(),
                detail: detail.clone(),
            });
            diags.push(diag("incomparable_scope", &from.root_id, detail));
            from_to_changed.clone()
        } else {
            let mut base_dirty: BTreeSet<String> = BTreeSet::new();
            for e in &base.entries {
                if e.head_dirty {
                    base_dirty.insert(e.path.clone());
                }
            }
            result.baseline_dirty = base_dirty.into_iter().collect();
            let (base_uncertain, base_global_gap) = incomparable_paths_for_pair(base, to);
            let mut bc = compare_entries(base, to);
            if !base_uncertain.is_empty() || base_global_gap {
                bc.added
                    .retain(|p| !base_global_gap && !base_uncertain.contains(p));
                bc.deleted
                    .retain(|p| !base_global_gap && !base_uncertain.contains(p));
                bc.modified
                    .retain(|d| !base_global_gap && !base_uncertain.contains(&d.path));
                bc.mode_changed
                    .retain(|p| !base_global_gap && !base_uncertain.contains(p));
            }
            let mut net = changed_path_union(&bc);
            if (base.manifest_ref != to.manifest_ref
                || ((base.root_kind == RootKind::ManifestRef
                    || to.root_kind == RootKind::ManifestRef)
                    && base.manifest_digest != to.manifest_digest))
                || from_to_changed.iter().any(|p| p == "<manifest_ref>")
            {
                net.push("<manifest_ref>".to_string());
                net.sort();
                net.dedup();
            }
            result.net_changes = net.clone();
            net
        }
    } else {
        if manifest_ref_changed {
            result.net_changes.push("<manifest_ref>".to_string());
        }
        from_to_changed.clone()
    };

    if let Some(ws) = write_set {
        let norm_ws: Vec<String> = ws.iter().map(|w| normalize_path_str(w)).collect();
        result.outside_write_set = effective_changes
            .iter()
            .filter(|p| {
                let np = normalize_path_str(p);
                !norm_ws.iter().any(|w| path_matches_prefix_or_exact(&np, w))
            })
            .cloned()
            .collect();
    }

    result.evidence_impact = paths_for_evidences(&from.root_id, &from_to_changed, evidences);

    let completeness = if partial {
        Completeness::Partial
    } else {
        Completeness::Complete
    };
    (result, completeness, diags)
}

// ---------------------------------------------------------------------------
// Verification evidence and outcome/freshness evaluation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationEvidence {
    pub verification_id: String,
    #[serde(default)]
    pub command_summary: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub explicit_status: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
    #[serde(default)]
    pub log_ref: Option<String>,
    #[serde(default)]
    pub log_digest: Option<String>,
    #[serde(default)]
    pub env_summary: Option<String>,
    #[serde(default)]
    pub toolchain_summary: Option<String>,
    pub root_id: String,
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default = "default_scope_version")]
    pub scope_version: String,
    #[serde(default)]
    pub input_paths: Option<Vec<String>>,
    #[serde(default)]
    pub before_snapshot_id: Option<String>,
    #[serde(default)]
    pub after_snapshot_id: Option<String>,
    #[serde(default)]
    pub contract_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationStatus {
    pub verification_id: String,
    pub source: String,
    pub command_summary: String,
    pub outcome: VerifyOutcome,
    pub freshness: VerifyFreshness,
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub log_available: bool,
    #[serde(default)]
    pub log_digest: Option<String>,
    pub changed_paths: Vec<String>,
    pub unknown_reasons: Vec<String>,
    pub stale_reasons: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}

fn default_scope_version() -> String {
    "v1".to_string()
}

pub fn collect_evidences_from_events(
    events: &[SnapshotEvent],
) -> (Vec<VerificationEvidence>, Vec<Diagnostic>) {
    let mut maps: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    let mut finished_seen: HashSet<String> = HashSet::new();
    let mut diags = Vec::new();

    for ev in events {
        if ev.kind != "verify.started" && ev.kind != "verify.finished" {
            continue;
        }
        let Value::Object(payload) = &ev.payload else {
            diags.push(diag(
                "evidence_payload_invalid",
                &ev.event_id,
                "验证事件 payload 不是 JSON 对象",
            ));
            continue;
        };
        let vid = payload
            .get("verification_id")
            .or_else(|| payload.get("id"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let Some(vid) = vid else {
            diags.push(diag(
                "missing_verification_id",
                &ev.event_id,
                "验证事件缺少 verification_id",
            ));
            continue;
        };

        let entry = maps.entry(vid.clone()).or_default();
        let is_finished = ev.kind == "verify.finished";
        if is_finished {
            if let (Some(old_exit), Some(new_exit)) = (
                entry.get("exit_code").and_then(|v| v.as_i64()),
                payload.get("exit_code").and_then(|v| v.as_i64()),
            ) && old_exit != new_exit
            {
                diags.push(diag(
                    "exit_code_conflict",
                    &vid,
                    format!("冲突的终态 exit_code：{old_exit} 与 {new_exit}"),
                ));
            }
            finished_seen.insert(vid.clone());
        }
        let already_finished = finished_seen.contains(&vid) && !is_finished;
        if !is_finished
            && (payload.get("exit_code").is_some_and(|v| !v.is_null())
                || payload.get("ended_at").is_some_and(|v| !v.is_null()))
        {
            diags.push(diag(
                "started_with_terminal_field",
                &vid,
                "verify.started 不应携带终态 exit_code/ended_at，已忽略",
            ));
        }
        for (k, v) in payload {
            if k == "recorded_at" {
                continue;
            }
            if !is_finished && (k == "exit_code" || k == "ended_at") {
                continue;
            }
            if already_finished && (k == "exit_code" || k == "ended_at" || k == "explicit_status") {
                continue;
            }
            let slot_empty = entry
                .get(k)
                .map(|existing| existing.is_null())
                .unwrap_or(true);
            if (is_finished || slot_empty) && !(v.is_null() && !slot_empty) {
                entry.insert(k.clone(), v.clone());
            }
        }
        entry.insert("verification_id".to_string(), Value::String(vid));
    }

    let mut out = Vec::new();
    for (vid, map) in maps {
        match serde_json::from_value::<VerificationEvidence>(Value::Object(map)) {
            Ok(ev) => out.push(ev),
            Err(e) => diags.push(diag(
                "evidence_parse_error",
                &vid,
                format!("验证证据字段解析失败：{e}"),
            )),
        }
    }
    (out, diags)
}

fn incomparable_paths_for_pair(
    from: &SnapshotManifest,
    to: &SnapshotManifest,
) -> (BTreeSet<String>, bool) {
    let mut paths = BTreeSet::new();
    let mut has_global_gap = false;
    for snap in [from, to] {
        for g in &snap.gaps {
            match &g.path {
                Some(p) if !p.is_empty() => {
                    paths.insert(p.clone());
                }
                _ => {
                    has_global_gap = true;
                }
            }
        }
        for e in &snap.entries {
            if e.kind == EntryKind::File && is_present(e) && e.worktree_sha256.is_none() {
                paths.insert(e.path.clone());
            }
        }
    }
    (paths, has_global_gap)
}

fn relevant_change_paths(
    from: &SnapshotManifest,
    to: &SnapshotManifest,
    input_paths: &Option<Vec<String>>,
) -> Vec<String> {
    let manifest_ref_changed = from.manifest_ref != to.manifest_ref
        || ((from.root_kind == RootKind::ManifestRef || to.root_kind == RootKind::ManifestRef)
            && from.manifest_digest != to.manifest_digest);
    let (uncertain_paths, has_global_gap) = incomparable_paths_for_pair(from, to);
    let mut paths = if has_global_gap {
        Vec::new()
    } else {
        let c = compare_entries(from, to);
        changed_path_union(&c)
    };
    if !uncertain_paths.is_empty() {
        paths.retain(|p| !uncertain_paths.contains(p));
    }
    if let Some(inputs) = input_paths {
        paths.retain(|p| inputs.iter().any(|ip| path_matches_prefix_or_exact(p, ip)));
    }
    if manifest_ref_changed && !paths.iter().any(|p| p == "<manifest_ref>") {
        paths.push("<manifest_ref>".to_string());
    }
    paths
}

fn snaps_scope_comparable(a: &SnapshotManifest, b: &SnapshotManifest) -> bool {
    a.root_id == b.root_id
        && a.scope_version == b.scope_version
        && a.workspace_id == b.workspace_id
        && a.root_kind == b.root_kind
}

fn snap_matches_ev_scope(s: &SnapshotManifest, ev: &VerificationEvidence) -> bool {
    s.root_id == ev.root_id
        && s.scope_version == ev.scope_version
        && s.workspace_id == ev.workspace_id
}

fn exclude_rule_overlaps_dir(rule: &str, dir: &str) -> bool {
    let r = rule.trim().trim_start_matches("./").trim_end_matches('/');
    if r.is_empty() {
        return false;
    }
    let child_prefix = format!("{dir}/");
    if !r.contains('*') && !r.contains('?') {
        return r.starts_with(&child_prefix);
    }
    if !r.contains('/') {
        // Basename glob (e.g. *.tmp) can match any child under dir.
        return true;
    }
    let lit_end = r.find(['*', '?']).unwrap_or(r.len());
    let lit = &r[..lit_end];
    lit.starts_with(&child_prefix) || child_prefix.starts_with(lit)
}

fn input_coverage_gaps(snap: &SnapshotManifest, inputs: &[String]) -> Vec<String> {
    if snap.root_kind == RootKind::ManifestRef {
        return Vec::new();
    }
    inputs
        .iter()
        .filter(|ip| {
            let p = normalize_path_str(ip);
            if is_excluded(&p, &snap.exclude_rules) || !is_included(&p, &snap.include_rules) {
                return true;
            }
            let child_prefix = format!("{p}/");
            let has_children = snap
                .entries
                .iter()
                .any(|e| e.path.starts_with(&child_prefix));
            if has_children {
                snap.exclude_rules
                    .iter()
                    .any(|r| exclude_rule_overlaps_dir(r, &p))
            } else {
                // Explicit file (or nonexistent path): needs a comparable entry, and unrelated
                // excludes on other paths must not taint it.
                !snap.entries.iter().any(|e| e.path == p)
            }
        })
        .cloned()
        .collect()
}

fn snap_matches_target_scope(
    s: &SnapshotManifest,
    target_root_id: Option<&str>,
    target_workspace_id: Option<&str>,
) -> bool {
    target_root_id.is_none_or(|tr| s.root_id == tr)
        && target_workspace_id.is_none_or(|tw| s.workspace_id.as_deref() == Some(tw))
}

fn parse_ts(s: &Option<String>) -> Option<DateTime<chrono::FixedOffset>> {
    s.as_deref()
        .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
}

pub fn evaluate_verifications(
    evidences: &[VerificationEvidence],
    snapshots: &BTreeMap<String, SnapshotManifest>,
    baseline: Option<&SnapshotManifest>,
    final_snap: Option<&SnapshotManifest>,
    expected_contract_digest: Option<&str>,
    target_root_id: Option<&str>,
    target_workspace_id: Option<&str>,
) -> (Vec<VerificationStatus>, Completeness, Vec<Diagnostic>) {
    let mut out = Vec::new();
    let mut all_diags = Vec::new();

    for ev in evidences {
        let mut status_diags: Vec<Diagnostic> = Vec::new();
        let ev_end = parse_ts(&ev.ended_at);
        let outcome = match (ev.explicit_status.as_deref(), ev.exit_code) {
            (Some("not_run"), _) => VerifyOutcome::NotRun,
            (Some("interrupted"), Some(n)) if n != 0 => VerifyOutcome::Failed,
            (Some("interrupted"), _) => VerifyOutcome::Unknown,
            (_, Some(0)) if ev_end.is_some() => VerifyOutcome::Passed,
            (_, Some(0)) => {
                status_diags.push(diag(
                    "missing_ended_at_for_pass",
                    &ev.verification_id,
                    "exit_code 为 0 但缺少有效 ended_at，不能判定 passed",
                ));
                VerifyOutcome::Unknown
            }
            (_, Some(_)) => VerifyOutcome::Failed,
            (_, None) => VerifyOutcome::Unknown,
        };

        let before = ev
            .before_snapshot_id
            .as_ref()
            .and_then(|id| snapshots.get(id));
        let after = ev
            .after_snapshot_id
            .as_ref()
            .and_then(|id| snapshots.get(id));

        let mut stale_reasons: Vec<String> = Vec::new();
        let mut unknown_reasons: Vec<String> = Vec::new();
        let mut changed_paths: BTreeSet<String> = BTreeSet::new();

        // 1. Contract digest comparison.
        if let Some(exp) = expected_contract_digest {
            match ev.contract_digest.as_deref() {
                Some(cd) if cd == exp => {}
                Some(_) => {
                    stale_reasons.push("验证契约摘要 contract_digest 与期望不一致".to_string())
                }
                None => unknown_reasons
                    .push("期望提供 contract_digest，但证据未记录契约摘要".to_string()),
            }
        }

        // 2 & 3. Relevant input changes between before/after and after/final.
        if let (Some(b), Some(a)) = (before, after) {
            let comparable = snaps_scope_comparable(b, a)
                && snap_matches_ev_scope(b, ev)
                && snap_matches_ev_scope(a, ev)
                && snap_matches_target_scope(b, target_root_id, target_workspace_id)
                && snap_matches_target_scope(a, target_root_id, target_workspace_id);
            if comparable {
                let ch = relevant_change_paths(b, a, &ev.input_paths);
                if !ch.is_empty() {
                    stale_reasons.push(format!(
                        "verify_before 与 verify_after 在相关输入上发生变更（{} 个路径）",
                        ch.len()
                    ));
                    for p in ch {
                        changed_paths.insert(p);
                    }
                }
            } else {
                unknown_reasons.push(
                    "before 与 after 快照范围（root/workspace/scope/root_kind）或目标范围不一致，无法比较变更"
                        .to_string(),
                );
            }
        }
        if let (Some(a), Some(f)) = (after, final_snap) {
            let comparable = snaps_scope_comparable(a, f)
                && snap_matches_ev_scope(a, ev)
                && snap_matches_ev_scope(f, ev)
                && snap_matches_target_scope(a, target_root_id, target_workspace_id)
                && snap_matches_target_scope(f, target_root_id, target_workspace_id);
            if comparable {
                let ch = relevant_change_paths(a, f, &ev.input_paths);
                if !ch.is_empty() {
                    stale_reasons.push(format!(
                        "verify_after 与 final 在相关输入上发生变更（{} 个路径）",
                        ch.len()
                    ));
                    for p in ch {
                        changed_paths.insert(p);
                    }
                }
            } else {
                unknown_reasons.push(
                    "after 与 final 快照范围（root/workspace/scope/root_kind）或目标范围不一致，无法比较变更"
                        .to_string(),
                );
            }
        }

        // 4. changed_during_scan relevance vs unrelated unexcluded impact.
        for (label, snap_opt) in [("before", before), ("after", after), ("final", final_snap)] {
            if let Some(snap) = snap_opt {
                if snap.changed_during_scan.is_empty() {
                    continue;
                }
                let scope_ok = snap_matches_ev_scope(snap, ev)
                    && snap_matches_target_scope(snap, target_root_id, target_workspace_id);
                if !scope_ok {
                    unknown_reasons.push(format!(
                        "{label} 快照的 root/workspace/scope 与证据或目标范围不一致，changed_during_scan 不作 stale 判定"
                    ));
                    continue;
                }
                let relevant: Vec<&String> = snap
                    .changed_during_scan
                    .iter()
                    .filter(|p| match &ev.input_paths {
                        Some(inputs) => inputs.iter().any(|ip| path_matches_prefix_or_exact(p, ip)),
                        None => true,
                    })
                    .collect();
                if !relevant.is_empty() {
                    stale_reasons.push(format!(
                        "相关路径出现在 {label} 快照的 changed_during_scan 中"
                    ));
                    for p in relevant {
                        changed_paths.insert(p.clone());
                    }
                }
                let unrelated_count = match &ev.input_paths {
                    Some(inputs) => snap
                        .changed_during_scan
                        .iter()
                        .filter(|p| !inputs.iter().any(|ip| path_matches_prefix_or_exact(p, ip)))
                        .count(),
                    None => 0,
                };
                if unrelated_count > 0 {
                    unknown_reasons.push(format!(
                        "{label} 快照存在 {} 个非映射路径 changed_during_scan，无法排除影响",
                        unrelated_count
                    ));
                }
            }
        }

        // Unknown checks: missing snapshots.
        if before.is_none() {
            unknown_reasons.push("缺少 verify_before 快照".to_string());
        }
        if after.is_none() {
            unknown_reasons.push("缺少 verify_after 快照".to_string());
        }
        if final_snap.is_none() {
            unknown_reasons.push("缺少 final 快照".to_string());
        }

        // Unknown checks: target root / workspace mismatch and mutual scope consistency.
        let snaps_present: Vec<&SnapshotManifest> =
            [before, after, final_snap].into_iter().flatten().collect();
        if let Some(tr) = target_root_id
            && (ev.root_id != tr || snaps_present.iter().any(|s| s.root_id != tr))
        {
            unknown_reasons.push(format!(
                "root_id 与目标集成根 {tr} 不匹配（Worker 工作树证据不能自动覆盖集成树）"
            ));
        }
        if let Some(tw) = target_workspace_id
            && (ev.workspace_id.as_deref() != Some(tw)
                || snaps_present
                    .iter()
                    .any(|s| s.workspace_id.as_deref() != Some(tw)))
        {
            unknown_reasons.push(format!(
                "workspace_id 与目标工作区 {tw} 不匹配（Worker 工作树证据不能自动覆盖集成树）"
            ));
        }
        let root_set: BTreeSet<&str> = std::iter::once(ev.root_id.as_str())
            .chain(snaps_present.iter().map(|s| s.root_id.as_str()))
            .collect();
        if root_set.len() > 1 {
            unknown_reasons.push("证据与前后/final 快照的 root_id 不一致".to_string());
        }
        let scope_set: BTreeSet<&str> = std::iter::once(ev.scope_version.as_str())
            .chain(snaps_present.iter().map(|s| s.scope_version.as_str()))
            .collect();
        if scope_set.len() > 1 {
            unknown_reasons.push("证据与前后/final 快照的 scope_version 不一致".to_string());
        }
        let ws_set: BTreeSet<&str> = snaps_present
            .iter()
            .filter_map(|s| s.workspace_id.as_deref())
            .collect();
        if ws_set.len() > 1
            || snaps_present.iter().any(|s| {
                s.workspace_id != ev.workspace_id
                    && !(s.workspace_id.is_none() && ev.workspace_id.is_none())
            })
        {
            unknown_reasons.push("快照之间或快照与证据的 workspace_id 不一致".to_string());
        }

        // Unknown checks: coverage gaps and missing content hashes.
        for (label, snap_opt) in [("before", before), ("after", after), ("final", final_snap)] {
            if let Some(snap) = snap_opt {
                if !snap.gaps.is_empty() {
                    unknown_reasons.push(format!(
                        "{label} 快照存在 {} 个覆盖缺口，采集不完整",
                        snap.gaps.len()
                    ));
                }
                let missing_hash_count = snap
                    .entries
                    .iter()
                    .filter(|e| {
                        e.kind == EntryKind::File && is_present(e) && e.worktree_sha256.is_none()
                    })
                    .count();
                if missing_hash_count > 0 {
                    unknown_reasons.push(format!(
                        "{label} 快照存在 {missing_hash_count} 个缺少 worktree_sha256 的普通文件，无法比较内容"
                    ));
                }
                if let Some(inputs) = &ev.input_paths {
                    let uncovered = input_coverage_gaps(snap, inputs);
                    if !uncovered.is_empty() {
                        unknown_reasons.push(format!(
                            "{label} 快照的 exclude/include 规则未覆盖 input_paths（{}），无法确认相关输入未变更",
                            uncovered.join(", ")
                        ));
                    }
                }
            }
        }

        // Unknown checks: timestamp comparability.
        let ev_start = parse_ts(&ev.started_at);
        if ev.started_at.is_none() || ev_start.is_none() {
            unknown_reasons.push("证据 started_at 缺失或无法解析".to_string());
        }
        if ev.ended_at.is_none() || ev_end.is_none() {
            unknown_reasons.push("证据 ended_at 缺失或无法解析".to_string());
        }
        if let (Some(s), Some(e)) = (ev_start, ev_end)
            && e < s
        {
            unknown_reasons.push("证据 ended_at 早于 started_at".to_string());
        }
        fn parse_scan_ts(
            label: &str,
            field: &str,
            raw: &str,
            unknown: &mut Vec<String>,
        ) -> Option<DateTime<chrono::FixedOffset>> {
            match DateTime::parse_from_rfc3339(raw) {
                Ok(dt) => Some(dt),
                Err(_) => {
                    unknown.push(format!("{label}.{field} 缺失或无法解析"));
                    None
                }
            }
        }
        let (b_start, b_end) = if let Some(b) = before {
            (
                parse_scan_ts(
                    "before",
                    "scan_started_at",
                    &b.scan_started_at,
                    &mut unknown_reasons,
                ),
                parse_scan_ts(
                    "before",
                    "scan_ended_at",
                    &b.scan_ended_at,
                    &mut unknown_reasons,
                ),
            )
        } else {
            (None, None)
        };
        if let (Some(s), Some(e)) = (b_start, b_end)
            && e < s
        {
            unknown_reasons.push("before 扫描结束早于扫描开始，时序不可比".to_string());
        }
        let (a_start, a_end) = if let Some(a) = after {
            (
                parse_scan_ts(
                    "after",
                    "scan_started_at",
                    &a.scan_started_at,
                    &mut unknown_reasons,
                ),
                parse_scan_ts(
                    "after",
                    "scan_ended_at",
                    &a.scan_ended_at,
                    &mut unknown_reasons,
                ),
            )
        } else {
            (None, None)
        };
        if let (Some(s), Some(e)) = (a_start, a_end)
            && e < s
        {
            unknown_reasons.push("after 扫描结束早于扫描开始，时序不可比".to_string());
        }
        let (f_start, f_end) = if let Some(f) = final_snap {
            (
                parse_scan_ts(
                    "final",
                    "scan_started_at",
                    &f.scan_started_at,
                    &mut unknown_reasons,
                ),
                parse_scan_ts(
                    "final",
                    "scan_ended_at",
                    &f.scan_ended_at,
                    &mut unknown_reasons,
                ),
            )
        } else {
            (None, None)
        };
        if let (Some(s), Some(e)) = (f_start, f_end)
            && e < s
        {
            unknown_reasons.push("final 扫描结束早于扫描开始，时序不可比".to_string());
        }
        if let (Some(b_end), Some(s)) = (b_end, ev_start)
            && b_end > s
        {
            unknown_reasons.push("before 扫描结束晚于命令开始，时序不可比".to_string());
        }
        if let (Some(a_end), Some(e)) = (a_end, ev_end)
            && a_end < e
        {
            unknown_reasons.push("after 扫描结束早于命令结束，时序不可比".to_string());
        }
        if let (Some(f_start), Some(a_end)) = (f_start, a_end)
            && f_start < a_end
        {
            unknown_reasons.push("final 扫描开始早于 after 扫描结束，时序不可比".to_string());
        }

        if baseline.is_none() {
            status_diags.push(diag(
                "missing_baseline",
                &ev.verification_id,
                "缺失基线，无法确认全程净改动",
            ));
        }
        {
            let mut seen_reasons = BTreeSet::new();
            unknown_reasons.retain(|r| seen_reasons.insert(r.clone()));
        }
        for reason in &unknown_reasons {
            status_diags.push(diag(
                "unknown_freshness_scope",
                &ev.verification_id,
                reason.clone(),
            ));
        }

        let freshness = if !stale_reasons.is_empty() {
            VerifyFreshness::Stale
        } else if !unknown_reasons.is_empty() {
            VerifyFreshness::Unknown
        } else {
            VerifyFreshness::Current
        };

        all_diags.extend(status_diags.iter().cloned());
        out.push(VerificationStatus {
            verification_id: ev.verification_id.clone(),
            source: "verification_evidence".to_string(),
            command_summary: ev.command_summary.clone(),
            outcome,
            freshness,
            exit_code: ev.exit_code,
            log_available: ev.log_ref.is_some() || ev.log_digest.is_some(),
            log_digest: ev.log_digest.clone(),
            changed_paths: changed_paths.into_iter().collect(),
            unknown_reasons,
            stale_reasons,
            diagnostics: status_diags,
        });
    }

    out.sort_by(|a, b| a.verification_id.cmp(&b.verification_id));
    let completeness = if all_diags.iter().any(|d| d.code != "missing_baseline") {
        Completeness::Partial
    } else {
        Completeness::Complete
    };
    (out, completeness, all_diags)
}

pub fn load_legacy_stamp_status(artifact_dir: &Path) -> Option<VerificationStatus> {
    let stamp_path = artifact_dir.join("stamp");
    if !stamp_path.is_file() {
        return None;
    }
    let stamp_text = fs::read_to_string(&stamp_path).unwrap_or_default();
    let command_summary = {
        let t = stamp_text.trim();
        if t.is_empty() {
            "legacy stamp".to_string()
        } else {
            t.to_string()
        }
    };
    let outcome = match fs::read_to_string(artifact_dir.join("verify.exit")) {
        Ok(raw) => match raw.trim().parse::<i32>() {
            Ok(0) => VerifyOutcome::Passed,
            Ok(_) => VerifyOutcome::Failed,
            Err(_) => VerifyOutcome::Unknown,
        },
        Err(_) => VerifyOutcome::Unknown,
    };
    let unknown_reasons =
        vec!["旧 stamp 来源覆盖范围低，缺少完整快照证据链，时效不可确认".to_string()];
    let diagnostics = vec![diag(
        "legacy_stamp_low_coverage",
        artifact_dir.display().to_string(),
        "旧 stamp 作为低覆盖来源展示，不提升为 Current",
    )];
    Some(VerificationStatus {
        verification_id: "legacy_stamp".to_string(),
        source: "legacy_stamp".to_string(),
        command_summary,
        outcome,
        freshness: VerifyFreshness::Unknown,
        exit_code: fs::read_to_string(artifact_dir.join("verify.exit"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok()),
        log_available: artifact_dir.join("verify.log").is_file(),
        log_digest: None,
        changed_paths: Vec::new(),
        unknown_reasons,
        stale_reasons: Vec::new(),
        diagnostics,
    })
}

pub fn write_set_from_tasks_file(path: &Path) -> Result<Vec<String>> {
    let raw = fs::read_to_string(path)?;
    let val: Value = serde_json::from_str(&raw)?;
    let arr = match &val {
        Value::Array(a) => a.as_slice(),
        Value::Object(map) => map
            .get("tasks")
            .and_then(|t| t.as_array())
            .map(|a| a.as_slice())
            .unwrap_or(&[]),
        _ => &[],
    };
    let mut set = BTreeSet::new();
    for task in arr {
        for field in ["write", "create"] {
            if let Some(items) = task.get(field).and_then(|v| v.as_array()) {
                for item in items.iter().filter_map(|v| v.as_str()) {
                    let n = normalize_path_str(item);
                    if !n.is_empty() && n != "." {
                        set.insert(n);
                    }
                }
            }
        }
    }
    Ok(set.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output()
            .expect("run git fixture command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn git_commit_all(dir: &Path) {
        git_ok(dir, &["add", "-A"]);
        git_ok(
            dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                "fixture",
            ],
        );
    }

    fn find_entry<'a>(m: &'a SnapshotManifest, path: &str) -> Option<&'a ManifestEntry> {
        m.entries.iter().find(|e| e.path == path)
    }

    fn write_at(dir: &Path, rel: &str, content: &str) {
        let p = dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, content).unwrap();
    }

    #[test]
    fn git_empty_repo_without_head_captures_untracked() {
        let tmp = tempfile::tempdir().unwrap();
        git_ok(tmp.path(), &["init", "-q"]);
        write_at(tmp.path(), "src/a.txt", "hello");
        let opts = CaptureOptions::default();
        let (m, comp, diags) = capture_snapshot(tmp.path(), &opts).unwrap();
        assert_eq!(m.root_kind, RootKind::Git);
        assert!(m.head.is_none());
        assert_eq!(comp, Completeness::Complete, "{diags:?}");
        let e = find_entry(&m, "src/a.txt").unwrap();
        assert_eq!(e.kind, EntryKind::File);
        assert!(e.head_dirty);
        assert!(e.worktree_sha256.is_some());
        assert_eq!(e.index_mode, None);
    }

    #[cfg(unix)]
    #[test]
    fn git_dirty_states_modes_symlink_submodule_and_index_untouched() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_ok(root, &["init", "-q"]);
        write_at(root, "tracked.txt", "v1\n");
        write_at(root, "staged.txt", "s1\n");
        write_at(root, "exec.sh", "#!/bin/sh\n");
        write_at(root, "wt_del.txt", "gone\n");
        write_at(root, "idx_del.txt", "gone-index\n");
        fs::set_permissions(root.join("exec.sh"), fs::Permissions::from_mode(0o644)).unwrap();
        git_commit_all(root);

        // Outside target for symlink escape check.
        let outside = tempfile::tempdir().unwrap();
        let secret_path = outside.path().join("outside_secret.txt");
        fs::write(&secret_path, "TOP_SECRET_OUTSIDE_CONTENT").unwrap();
        symlink(&secret_path, root.join("link_out")).unwrap();

        // Staged then edited again.
        write_at(root, "staged.txt", "s2\n");
        git_ok(root, &["add", "staged.txt"]);
        let expected_index_oid = String::from_utf8(
            Command::new("git")
                .args(["rev-parse", ":staged.txt"])
                .current_dir(root)
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();
        write_at(root, "staged.txt", "s3-edited\n");
        // Dirty unstaged on tracked.txt
        write_at(root, "tracked.txt", "dirty\n");
        // Worktree delete
        fs::remove_file(root.join("wt_del.txt")).unwrap();
        // Index delete via git rm
        git_ok(root, &["rm", "-q", "idx_del.txt"]);
        // Exec mode change 0644 -> 0755
        fs::set_permissions(root.join("exec.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        // Untracked
        write_at(root, "new_file.txt", "brand new\n");
        // Fake submodule gitlink in index (160000) without network clone.
        git_ok(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000,0123456789012345678901234567890123456789,sub_mod",
            ],
        );

        let index_path = root.join(".git/index");
        let idx_before = fs::read(&index_path).unwrap();
        let mtime_before = fs::metadata(&index_path).unwrap().modified().unwrap();

        let (m, comp, _diags) = capture_snapshot(root, &CaptureOptions::default()).unwrap();

        let idx_after = fs::read(&index_path).unwrap();
        let mtime_after = fs::metadata(&index_path).unwrap().modified().unwrap();
        assert_eq!(idx_before, idx_after, ".git/index bytes must not change");
        assert_eq!(
            mtime_before, mtime_after,
            ".git/index mtime must not change"
        );

        assert_eq!(comp, Completeness::Partial, "submodule gap forces Partial");
        assert!(m.gaps.iter().any(|g| g.code == "submodule_uncovered"));

        let staged = find_entry(&m, "staged.txt").unwrap();
        assert_eq!(
            staged.worktree_sha256.as_deref(),
            Some(sha256_hex_bytes(b"s3-edited\n").as_str())
        );
        assert_eq!(
            staged.index_oid.as_deref(),
            Some(expected_index_oid.as_str())
        );
        assert!(staged.head_dirty);

        let exec = find_entry(&m, "exec.sh").unwrap();
        assert_eq!(exec.mode, Some(0o755));
        assert!(exec.head_dirty);

        let wt_del = find_entry(&m, "wt_del.txt").unwrap();
        assert_eq!(wt_del.kind, EntryKind::Deleted);
        assert_eq!(wt_del.deleted_state.as_deref(), Some("worktree_deleted"));

        let idx_del = find_entry(&m, "idx_del.txt").unwrap();
        assert_eq!(idx_del.kind, EntryKind::Deleted);
        assert_eq!(idx_del.deleted_state.as_deref(), Some("index_deleted"));

        let untracked = find_entry(&m, "new_file.txt").unwrap();
        assert!(untracked.head_dirty);

        let link = find_entry(&m, "link_out").unwrap();
        assert_eq!(link.kind, EntryKind::Symlink);
        assert_eq!(
            link.symlink_target.as_deref(),
            Some(secret_path.to_string_lossy().as_ref())
        );
        assert!(link.worktree_sha256.is_none());

        let ser = serde_json::to_string(&m).unwrap();
        assert!(!ser.contains("TOP_SECRET_OUTSIDE_CONTENT"));

        let sub = find_entry(&m, "sub_mod").unwrap();
        assert_eq!(sub.kind, EntryKind::Submodule);
        assert_eq!(m.submodules.len(), 1);
        assert!(!m.submodules[0].covered);
    }

    #[test]
    fn directory_defaults_rules_special_chars_budget_and_mtime_size_independence() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_at(root, ".git/config", "[core]\n");
        write_at(root, ".preen/flow/state.json", "{}");
        write_at(root, "Cargo.lock", "lock");
        write_at(root, "package-lock.json", "{}");
        write_at(root, "bun.lock", "lockb");
        write_at(root, "vitest.config.ts", "export default {}");
        write_at(root, "src/lib.rs", "fn main() {}");
        write_at(root, "target/debug/bin", "artifact");
        let weird_name = if cfg!(windows) {
            "weird name (1).txt"
        } else {
            "weird:name\nfile.txt"
        };
        write_at(root, weird_name, "special");

        let opts = CaptureOptions {
            exclude_rules: vec![".git".into(), ".preen".into(), "target".into()],
            ..Default::default()
        };
        let (m, comp, _) = capture_snapshot(root, &opts).unwrap();
        assert_eq!(comp, Completeness::Complete);
        assert_eq!(m.root_kind, RootKind::Directory);
        assert!(find_entry(&m, ".git/config").is_none());
        assert!(find_entry(&m, ".preen/flow/state.json").is_none());
        assert!(find_entry(&m, "target/debug/bin").is_none());
        assert!(m.coverage.excluded_count >= 3);
        assert!(find_entry(&m, "Cargo.lock").is_some());
        assert!(find_entry(&m, "package-lock.json").is_some());
        assert!(find_entry(&m, "bun.lock").is_some());
        assert!(find_entry(&m, "vitest.config.ts").is_some());
        assert!(find_entry(&m, weird_name).is_some());

        // Include rules restrict to src/.
        let inc_opts = CaptureOptions {
            include_rules: vec!["src".into()],
            ..Default::default()
        };
        let (m_inc, _, _) = capture_snapshot(root, &inc_opts).unwrap();
        assert!(find_entry(&m_inc, "src/lib.rs").is_some());
        assert!(find_entry(&m_inc, "Cargo.lock").is_none());

        // Glob include/exclude.
        let glob_opts = CaptureOptions {
            include_rules: vec!["*.lock".into()],
            ..Default::default()
        };
        let (m_glob, _, _) = capture_snapshot(root, &glob_opts).unwrap();
        assert!(find_entry(&m_glob, "Cargo.lock").is_some());
        assert!(find_entry(&m_glob, "src/lib.rs").is_none());

        // Length-prefixed digest collision resistance and order independence.
        let base_e = ManifestEntry {
            path: "a".into(),
            kind: EntryKind::File,
            mode: Some(0o644),
            worktree_sha256: Some("aa".into()),
            symlink_target: None,
            index_mode: None,
            index_oid: None,
            deleted_state: None,
            head_dirty: false,
        };
        let mut e1 = base_e.clone();
        e1.path = "a:b\nc".into();
        let mut e2 = base_e.clone();
        e2.path = "a".into();
        e2.worktree_sha256 = Some("b:c\n".into());
        assert_ne!(
            compute_manifest_digest("r", "v1", None, &[e1.clone()]),
            compute_manifest_digest("r", "v1", None, &[e2.clone()])
        );
        let mut x = base_e.clone();
        x.path = "a:b".into();
        let mut y = base_e.clone();
        y.path = "c\n".into();
        let d1 = compute_manifest_digest("r", "v1", None, &[x.clone(), y.clone()]);
        let d2 = compute_manifest_digest("r", "v1", None, &[y, x]);
        assert_eq!(d1, d2, "digest independent of input order");

        // Budgets trigger Partial and specific gaps.
        let small_opts = CaptureOptions {
            limits: ScanLimits {
                max_file_bytes: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        let (m_small, c_small, _) = capture_snapshot(root, &small_opts).unwrap();
        assert_eq!(c_small, Completeness::Partial);
        assert!(m_small.gaps.iter().any(|g| g.code == "file_too_large"));

        let file_budget = CaptureOptions {
            limits: ScanLimits {
                max_files: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let (m_fb, c_fb, _) = capture_snapshot(root, &file_budget).unwrap();
        assert_eq!(c_fb, Completeness::Partial);
        assert!(m_fb.gaps.iter().any(|g| g.code == "budget_files_exceeded"));

        let byte_budget = CaptureOptions {
            limits: ScanLimits {
                max_total_bytes: 5,
                ..Default::default()
            },
            ..Default::default()
        };
        let (m_bb, c_bb, _) = capture_snapshot(root, &byte_budget).unwrap();
        assert_eq!(c_bb, Completeness::Partial);
        assert!(m_bb.gaps.iter().any(|g| g.code == "budget_bytes_exceeded"));
    }

    #[test]
    fn same_size_same_mtime_content_change_detected_by_diff() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_at(root, "same.txt", "AAAA");
        write_at(root, "ref.txt", "xxxx");
        let (m1, _, _) = capture_snapshot(root, &CaptureOptions::default()).unwrap();
        // Rewrite with identical length, restore identical mtime from ref.txt.
        write_at(root, "same.txt", "BBBB");
        let st = Command::new("touch")
            .arg("-r")
            .arg(root.join("ref.txt"))
            .arg(root.join("same.txt"))
            .status();
        if let Ok(s) = st
            && s.success()
        {
            let (m2, _, _) = capture_snapshot(root, &CaptureOptions::default()).unwrap();
            let (d, _, _) = diff_snapshots(&m1, &m2, None, None, &[]);
            assert!(d.modified.iter().any(|i| i.path == "same.txt"));
        }
        // Also verify pure diff catches content difference with equal size regardless of mtime.
        let mut e1 = find_entry(&m1, "same.txt").unwrap().clone();
        let mut e2 = e1.clone();
        e1.worktree_sha256 = Some(sha256_hex_bytes(b"AAAA"));
        e2.worktree_sha256 = Some(sha256_hex_bytes(b"BBBB"));
        e1.path = "only.txt".into();
        e2.path = "only.txt".into();
        let mut s1 = m1.clone();
        let mut s2 = m1.clone();
        s1.entries = vec![e1];
        s2.entries = vec![e2];
        let (d, _, _) = diff_snapshots(&s1, &s2, None, None, &[]);
        assert!(d.modified.iter().any(|i| i.path == "only.txt"));
    }

    fn make_entry(
        path: &str,
        kind: EntryKind,
        sha: Option<&str>,
        mode: u32,
        dirty: bool,
    ) -> ManifestEntry {
        ManifestEntry {
            path: path.into(),
            kind,
            mode: Some(mode),
            worktree_sha256: sha.map(|s| sha256_hex_bytes(s.as_bytes())),
            symlink_target: if kind == EntryKind::Symlink {
                sha.map(|s| s.to_string())
            } else {
                None
            },
            index_mode: None,
            index_oid: None,
            deleted_state: None,
            head_dirty: dirty,
        }
    }

    fn make_snap(
        id: &str,
        root_id: &str,
        ws: Option<&str>,
        point: CapturePoint,
        start: &str,
        end: &str,
        entries: Vec<ManifestEntry>,
    ) -> SnapshotManifest {
        SnapshotManifest {
            schema_version: FLOW_TASKS_SCHEMA_VERSION.into(),
            snapshot_id: id.into(),
            point,
            root_id: root_id.into(),
            workspace_id: ws.map(|s| s.to_string()),
            root_kind: RootKind::Git,
            scope_version: "v1".into(),
            include_rules: vec![],
            exclude_rules: vec![".git".into(), ".preen".into()],
            scan_started_at: start.into(),
            scan_ended_at: end.into(),
            changed_during_scan: vec![],
            gaps: vec![],
            head: None,
            manifest_digest: compute_manifest_digest(root_id, "v1", None, &entries),
            entries,
            submodules: vec![],
            manifest_ref: None,
            coverage: SnapshotCoverage {
                included_files: 0,
                included_symlinks: 0,
                excluded_count: 0,
                deleted_count: 0,
                submodule_count: 0,
                total_bytes_hashed: 0,
                exclude_rules_applied: vec![],
                include_rules_applied: vec![],
                uncovered_notes: vec![],
            },
        }
    }

    #[test]
    fn diff_full_categories_baseline_write_set_and_multi_root() {
        let from = make_snap(
            "s-from",
            "r1",
            Some("ws"),
            CapturePoint::Integrated,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:01Z",
            vec![
                make_entry("mod.txt", EntryKind::File, Some("v1"), 0o644, false),
                make_entry("mode.sh", EntryKind::File, Some("same"), 0o644, false),
                make_entry("del.txt", EntryKind::File, Some("d"), 0o644, false),
                make_entry("stay.txt", EntryKind::File, Some("st"), 0o644, false),
            ],
        );
        let to = make_snap(
            "s-to",
            "r1",
            Some("ws"),
            CapturePoint::Integrated,
            "2026-01-01T00:10:00Z",
            "2026-01-01T00:10:01Z",
            vec![
                make_entry("mod.txt", EntryKind::File, Some("v2"), 0o644, false),
                make_entry("mode.sh", EntryKind::File, Some("same"), 0o755, false),
                make_entry("add.txt", EntryKind::File, Some("a"), 0o644, false),
                make_entry("stay.txt", EntryKind::File, Some("st"), 0o644, false),
            ],
        );
        let baseline = make_snap(
            "s-base",
            "r1",
            Some("ws"),
            CapturePoint::Baseline,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:01Z",
            vec![
                make_entry("mod.txt", EntryKind::File, Some("v0"), 0o644, true),
                make_entry("pre_dirty.txt", EntryKind::File, Some("pd"), 0o644, true),
                make_entry("del.txt", EntryKind::File, Some("d"), 0o644, false),
            ],
        );
        let ev = VerificationEvidence {
            verification_id: "v-mapped".into(),
            command_summary: "test".into(),
            cwd: None,
            exit_code: Some(0),
            explicit_status: None,
            started_at: None,
            ended_at: None,
            log_ref: None,
            log_digest: None,
            env_summary: None,
            toolchain_summary: None,
            root_id: "r1".into(),
            workspace_id: Some("ws".into()),
            scope_version: "v1".into(),
            input_paths: Some(vec!["mod.txt".into()]),
            before_snapshot_id: None,
            after_snapshot_id: None,
            contract_digest: None,
        };
        let mut ev_other_root = ev.clone();
        ev_other_root.verification_id = "other-root".into();
        ev_other_root.root_id = "r2".into();
        let mut ev_no_map = ev.clone();
        ev_no_map.verification_id = "v-unmapped".into();
        ev_no_map.input_paths = None;

        let ws = vec!["mod.txt".to_string(), "add.txt".to_string()];
        let (d, comp, _) = diff_snapshots(
            &from,
            &to,
            Some(&baseline),
            Some(&ws),
            &[ev.clone(), ev_other_root, ev_no_map],
        );
        assert_eq!(comp, Completeness::Complete);
        assert_eq!(d.added, vec!["add.txt".to_string()]);
        assert_eq!(d.deleted, vec!["del.txt".to_string()]);
        assert_eq!(d.modified.len(), 1);
        assert_eq!(d.modified[0].path, "mod.txt");
        assert_eq!(d.mode_changed, vec!["mode.sh".to_string()]);
        assert_eq!(d.baseline_dirty, vec!["mod.txt", "pre_dirty.txt"]);
        assert!(d.net_changes.contains(&"del.txt".to_string()));
        assert!(d.net_changes.contains(&"mode.sh".to_string()));
        assert!(d.outside_write_set.contains(&"del.txt".to_string()));
        assert!(d.outside_write_set.contains(&"mode.sh".to_string()));
        assert!(!d.outside_write_set.contains(&"add.txt".to_string()));
        assert_eq!(d.evidence_impact.len(), 2);
        let unmapped = d
            .evidence_impact
            .iter()
            .find(|i| i.verification_id == "v-unmapped")
            .unwrap();
        assert!(unmapped.reason.contains("未提供 input_paths"));
        assert!(d.author_note.contains("不从 diff 推断作者"));

        // Directory prefix in write_set.
        let ws_dir = vec![".".to_string()];
        let (d_all_ws, _, _) = diff_snapshots(&from, &to, None, Some(&ws_dir), &[]);
        assert!(d_all_ws.outside_write_set.is_empty());
        let ws_sub = vec!["src".to_string()];
        let _ = ws_sub;

        // Cross root incomparable.
        let mut other_root = to.clone();
        other_root.root_id = "r2".into();
        let (d_cross, c_cross, diags_cross) = diff_snapshots(&from, &other_root, None, None, &[]);
        assert_eq!(c_cross, Completeness::Partial);
        assert!(!d_cross.incomparable.is_empty());
        assert!(!diags_cross.is_empty());

        // Scope version mismatch.
        let mut other_scope = to.clone();
        other_scope.scope_version = "v2".into();
        let (_, c_scope, _) = diff_snapshots(&from, &other_scope, None, None, &[]);
        assert_eq!(c_scope, Completeness::Partial);

        // Gaps / missing hash incomparable.
        let mut gap_from = from.clone();
        gap_from.gaps.push(SnapshotGap {
            code: "file_too_large".into(),
            path: Some("big.bin".into()),
            message: "too large".into(),
        });
        let (d_gap, c_gap, _) = diff_snapshots(&gap_from, &to, None, None, &[]);
        assert_eq!(c_gap, Completeness::Partial);
        assert!(!d_gap.incomparable.is_empty());

        let mut nohash = to.clone();
        nohash.entries[0].worktree_sha256 = None;
        let (_, c_nh, _) = diff_snapshots(&from, &nohash, None, None, &[]);
        assert_eq!(c_nh, Completeness::Partial);
    }

    #[test]
    fn snapshot_save_load_and_load_all() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = make_snap(
            "snap-1",
            "r1",
            None,
            CapturePoint::Baseline,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:01Z",
            vec![make_entry(
                "a.txt",
                EntryKind::File,
                Some("x"),
                0o644,
                false,
            )],
        );
        let path = save_snapshot(tmp.path(), "run-1", &snap).unwrap();
        assert!(path.is_file());
        let loaded = load_snapshot(Some(tmp.path()), Some("run-1"), "snap-1").unwrap();
        assert_eq!(loaded.snapshot_id, "snap-1");
        let by_path = load_snapshot(None, None, path.to_str().unwrap()).unwrap();
        assert_eq!(by_path, loaded);
        fs::write(path.parent().unwrap().join(".tmp.123.json"), b"broken").unwrap();
        let (all, diags) = load_all_run_snapshots(tmp.path(), "run-1");
        assert_eq!(all.len(), 1);
        assert!(diags.is_empty());
        assert!(save_snapshot(tmp.path(), "../evil", &snap).is_err());
    }

    fn sample_event(run_id: &str, event_id: &str, kind: &str, payload: Value) -> SnapshotEvent {
        SnapshotEvent {
            schema_version: FLOW_TASKS_SCHEMA_VERSION.into(),
            run_id: run_id.into(),
            source_id: "src-1".into(),
            event_id: event_id.into(),
            source_seq: None,
            kind: kind.into(),
            occurred_at: "2026-01-01T00:00:05Z".into(),
            recorded_at: "2026-01-01T00:00:06Z".into(),
            payload,
        }
    }

    #[test]
    fn record_events_atomic_dedup_conflict_sensitive_and_load_filter() {
        let tmp = tempfile::tempdir().unwrap();
        let ev1 = sample_event(
            "run-ev",
            "e1",
            "verify.finished",
            json!({"verification_id": "v1", "exit_code": 0}),
        );
        let r1 = record_snapshot_event(tmp.path(), &ev1).unwrap();
        assert!(matches!(r1, SnapshotRecordOutcome::Recorded { .. }));
        let mut ev2 = ev1.clone();
        ev2.recorded_at = "2026-01-02T00:00:00Z".into();
        let r2 = record_snapshot_event(tmp.path(), &ev2).unwrap();
        assert!(matches!(r2, SnapshotRecordOutcome::Deduplicated { .. }));

        let mut ev3 = ev1.clone();
        ev3.payload = json!({"verification_id": "v1", "exit_code": 1});
        let r3 = record_snapshot_event(tmp.path(), &ev3).unwrap();
        match r3 {
            SnapshotRecordOutcome::Conflict { reason, path, .. } => {
                assert!(reason.contains("event_conflict"));
                let raw = fs::read_to_string(path).unwrap();
                assert!(raw.contains("\"exit_code\": 0"));
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        for bad in ["raw_output", "Secret", "TOKEN", "Env", "api_key", "secrets"] {
            let mut p = json!({"outer": [{}, {}]});
            p["outer"][1][bad] = json!("x");
            let bad_ev = sample_event("run-ev", "bad", "snapshot.captured", p);
            assert!(
                record_snapshot_event(tmp.path(), &bad_ev).is_err(),
                "must reject {bad}"
            );
        }
        let bad_kind = sample_event("run-ev", "bk", "task.dispatched", json!({}));
        assert!(record_snapshot_event(tmp.path(), &bad_kind).is_err());

        // Manually place flow_tasks event and corrupt json and .tmp file in same events dir.
        let dir = tmp.path().join(".preen/flow/runs/run-ev/events");
        let task_ev = json!({
            "schema_version": FLOW_TASKS_SCHEMA_VERSION,
            "run_id": "run-ev",
            "source_id": "task-src",
            "event_id": "t1",
            "kind": "task.dispatched",
            "occurred_at": "2026-01-01T00:00:00Z",
            "recorded_at": "2026-01-01T00:00:01Z",
            "payload": {}
        });
        fs::write(
            dir.join("task1.json"),
            serde_json::to_string(&task_ev).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("corrupt.json"), b"{not json").unwrap();
        fs::write(dir.join(".tmp.99.json"), b"{not json").unwrap();

        let (loaded, diags) = load_snapshot_events(tmp.path(), "run-ev");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].event_id, "e1");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "event_parse_error");
    }

    fn ts(min_offset_sec: i64) -> String {
        let base = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
        (base + chrono::Duration::seconds(min_offset_sec)).to_rfc3339()
    }

    fn good_evidence() -> VerificationEvidence {
        VerificationEvidence {
            verification_id: "v-check".into(),
            command_summary: "cargo test".into(),
            cwd: None,
            exit_code: Some(0),
            explicit_status: None,
            started_at: Some(ts(10)),
            ended_at: Some(ts(20)),
            log_ref: Some("verify.log".into()),
            log_digest: None,
            env_summary: None,
            toolchain_summary: None,
            root_id: "root-int".into(),
            workspace_id: Some("ws-int".into()),
            scope_version: "v1".into(),
            input_paths: None,
            before_snapshot_id: Some("before".into()),
            after_snapshot_id: Some("after".into()),
            contract_digest: Some("c1".into()),
        }
    }

    fn eval_fixture() -> (BTreeMap<String, SnapshotManifest>, SnapshotManifest) {
        let files = vec![make_entry(
            "src/a.rs",
            EntryKind::File,
            Some("v1"),
            0o644,
            false,
        )];
        let before = make_snap(
            "before",
            "root-int",
            Some("ws-int"),
            CapturePoint::VerifyBefore,
            &ts(0),
            &ts(5),
            files.clone(),
        );
        let after = make_snap(
            "after",
            "root-int",
            Some("ws-int"),
            CapturePoint::VerifyAfter,
            &ts(20),
            &ts(25),
            files.clone(),
        );
        let fin = make_snap(
            "final",
            "root-int",
            Some("ws-int"),
            CapturePoint::Final,
            &ts(30),
            &ts(31),
            files,
        );
        let mut map = BTreeMap::new();
        map.insert("before".to_string(), before);
        map.insert("after".to_string(), after);
        (map, fin)
    }

    #[test]
    fn evaluate_outcomes_and_freshness_separated_matrix() {
        let (snaps, fin) = eval_fixture();
        let baseline = snaps.get("before").unwrap().clone();

        // Clean current with missing baseline still Current and has baseline diagnostic.
        let (st, _, diags) = evaluate_verifications(
            &[good_evidence()],
            &snaps,
            None,
            Some(&fin),
            Some("c1"),
            Some("root-int"),
            Some("ws-int"),
        );
        assert_eq!(st[0].outcome, VerifyOutcome::Passed);
        assert_eq!(st[0].freshness, VerifyFreshness::Current);
        assert!(
            st[0]
                .diagnostics
                .iter()
                .any(|d| d.message.contains("缺失基线"))
        );
        let _ = diags;

        // With baseline and full comparability -> Complete completeness.
        let (st_b, c_b, _) = evaluate_verifications(
            &[good_evidence()],
            &snaps,
            Some(&baseline),
            Some(&fin),
            Some("c1"),
            Some("root-int"),
            Some("ws-int"),
        );
        assert_eq!(st_b[0].freshness, VerifyFreshness::Current);
        assert_eq!(c_b, Completeness::Complete);

        // log-only never guesses pass.
        let mut log_only = good_evidence();
        log_only.exit_code = None;
        log_only.log_ref = Some("log.txt".into());
        log_only.command_summary = "PASS ok success".into();
        let (st_log, _, _) = evaluate_verifications(
            &[log_only],
            &snaps,
            Some(&baseline),
            Some(&fin),
            Some("c1"),
            Some("root-int"),
            Some("ws-int"),
        );
        assert_eq!(st_log[0].outcome, VerifyOutcome::Unknown);
        assert!(st_log[0].log_available);

        // Failed / NotRun / Interrupted outcome mapping.
        let mut failed = good_evidence();
        failed.exit_code = Some(101);
        let mut not_run = good_evidence();
        not_run.explicit_status = Some("not_run".into());
        not_run.exit_code = None;
        let mut inter = good_evidence();
        inter.explicit_status = Some("interrupted".into());
        inter.exit_code = None;
        let (multi, _, _) = evaluate_verifications(
            &[failed, not_run, inter],
            &snaps,
            Some(&baseline),
            Some(&fin),
            Some("c1"),
            None,
            None,
        );
        assert_eq!(multi.len(), 3);
        assert_eq!(multi[0].outcome, VerifyOutcome::Failed);
        assert!(multi.iter().any(|s| s.outcome == VerifyOutcome::NotRun));
        assert!(multi.iter().any(|s| s.outcome == VerifyOutcome::Unknown));

        // Time incomparable: before ends after started.
        let (mut bad_time_snaps, fin2) = eval_fixture();
        bad_time_snaps.get_mut("before").unwrap().scan_ended_at = ts(15);
        let (st_t, _, _) = evaluate_verifications(
            &[good_evidence()],
            &bad_time_snaps,
            Some(&baseline),
            Some(&fin2),
            Some("c1"),
            None,
            None,
        );
        assert_eq!(st_t[0].freshness, VerifyFreshness::Unknown);

        // Missing before / after / final.
        let mut no_b = good_evidence();
        no_b.before_snapshot_id = Some("missing-id".into());
        let (st_mb, _, _) = evaluate_verifications(
            &[no_b],
            &snaps,
            Some(&baseline),
            Some(&fin),
            None,
            None,
            None,
        );
        assert_eq!(st_mb[0].freshness, VerifyFreshness::Unknown);
        let (st_mf, _, _) = evaluate_verifications(
            &[good_evidence()],
            &snaps,
            Some(&baseline),
            None,
            Some("c1"),
            None,
            None,
        );
        assert_eq!(st_mf[0].freshness, VerifyFreshness::Unknown);

        // Worker worktree does not cover integration root/workspace.
        let (st_w, _, _) = evaluate_verifications(
            &[good_evidence()],
            &snaps,
            Some(&baseline),
            Some(&fin),
            Some("c1"),
            Some("other-root"),
            Some("ws-int"),
        );
        assert_eq!(st_w[0].freshness, VerifyFreshness::Unknown);
        let (st_w2, _, _) = evaluate_verifications(
            &[good_evidence()],
            &snaps,
            Some(&baseline),
            Some(&fin),
            Some("c1"),
            Some("root-int"),
            Some("other-ws"),
        );
        assert_eq!(st_w2[0].freshness, VerifyFreshness::Unknown);

        // Contract changed or post-test edit -> Stale and priority over Unknown.
        let mut stale_ev = good_evidence();
        stale_ev.after_snapshot_id = None; // also missing after -> unknown reason exists
        let (st_c, _, _) = evaluate_verifications(
            &[stale_ev.clone()],
            &snaps,
            Some(&baseline),
            Some(&fin),
            Some("different-contract"),
            None,
            None,
        );
        assert_eq!(st_c[0].freshness, VerifyFreshness::Stale);
        assert!(!st_c[0].unknown_reasons.is_empty());

        // Test-after edit: final differs from after on unrelated path, ev has input_paths so unrelated change not stale.
        let (mut s_indep, mut fin_indep) = eval_fixture();
        fin_indep.entries.push(make_entry(
            "docs/other.md",
            EntryKind::File,
            Some("changed"),
            0o644,
            false,
        ));
        fin_indep.manifest_digest = compute_manifest_digest(
            &fin_indep.root_id,
            &fin_indep.scope_version,
            None,
            &fin_indep.entries,
        );
        let mut ev_indep = good_evidence();
        ev_indep.input_paths = Some(vec!["src/a.rs".into()]);
        let (st_ind, _, _) = evaluate_verifications(
            &[ev_indep.clone()],
            &s_indep,
            Some(&baseline),
            Some(&fin_indep),
            Some("c1"),
            None,
            None,
        );
        assert_eq!(st_ind[0].freshness, VerifyFreshness::Current);

        // And change inside input_paths -> Stale.
        fin_indep.entries.push(make_entry(
            "src/a.rs",
            EntryKind::File,
            Some("changed2"),
            0o644,
            false,
        ));
        // Use a separate final without duplicate path by modifying existing src/a.rs sha.
        let mut fin_mod = fin.clone();
        fin_mod.entries[0].worktree_sha256 = Some(sha256_hex_bytes(b"changed"));
        let (st_in_stale, _, _) = evaluate_verifications(
            &[ev_indep],
            &s_indep,
            Some(&baseline),
            Some(&fin_mod),
            Some("c1"),
            None,
            None,
        );
        assert_eq!(st_in_stale[0].freshness, VerifyFreshness::Stale);
        s_indep.clear();
    }

    #[test]
    fn snapshot_scan_timestamp_parse_and_inversion_yield_unknown() {
        let base = eval_fixture();
        let check = |snaps: &BTreeMap<String, SnapshotManifest>, fin: &SnapshotManifest| {
            let baseline = snaps.get("before").unwrap().clone();
            let (st, _, _) = evaluate_verifications(
                &[good_evidence()],
                snaps,
                Some(&baseline),
                Some(fin),
                Some("c1"),
                None,
                None,
            );
            assert_eq!(
                st[0].freshness,
                VerifyFreshness::Unknown,
                "{:?}",
                st[0].unknown_reasons
            );
            st[0].unknown_reasons.clone()
        };

        let (mut snaps, fin) = (base.0.clone(), base.1.clone());
        snaps.get_mut("before").unwrap().scan_started_at = "bad".into();
        let r = check(&snaps, &fin);
        assert!(r.contains(&"before.scan_started_at 缺失或无法解析".to_string()));
        assert_eq!(
            r.iter()
                .filter(|m| *m == "before.scan_started_at 缺失或无法解析")
                .count(),
            1
        );

        let (mut snaps, fin) = (base.0.clone(), base.1.clone());
        snaps.get_mut("before").unwrap().scan_started_at = ts(6);
        check(&snaps, &fin);

        let (mut snaps, fin) = (base.0.clone(), base.1.clone());
        snaps.get_mut("after").unwrap().scan_started_at = "bad".into();
        check(&snaps, &fin);

        let (_, mut fin_bad) = (base.0.clone(), base.1.clone());
        fin_bad.scan_ended_at = "bad".into();
        check(&base.0, &fin_bad);

        let (mut snaps, fin) = (base.0.clone(), base.1.clone());
        snaps.get_mut("after").unwrap().scan_started_at = ts(26);
        check(&snaps, &fin);

        let (snaps, mut fin) = (base.0.clone(), base.1.clone());
        fin.scan_started_at = ts(32);
        check(&snaps, &fin);
    }

    #[test]
    fn legacy_stamp_and_evidence_event_merge() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(load_legacy_stamp_status(tmp.path()).is_none());
        fs::write(tmp.path().join("stamp"), "cargo test\n").unwrap();
        fs::write(tmp.path().join("verify.log"), "all PASS success ok\n").unwrap();
        let st_no_exit = load_legacy_stamp_status(tmp.path()).unwrap();
        assert_eq!(st_no_exit.source, "legacy_stamp");
        assert_eq!(st_no_exit.outcome, VerifyOutcome::Unknown);
        assert_eq!(st_no_exit.freshness, VerifyFreshness::Unknown);
        assert!(st_no_exit.log_available);

        fs::write(tmp.path().join("verify.exit"), "0\n").unwrap();
        let st0 = load_legacy_stamp_status(tmp.path()).unwrap();
        assert_eq!(st0.outcome, VerifyOutcome::Passed);
        assert_eq!(st0.freshness, VerifyFreshness::Unknown);

        fs::write(tmp.path().join("verify.exit"), "SKIPPED").unwrap();
        assert_eq!(
            load_legacy_stamp_status(tmp.path()).unwrap().outcome,
            VerifyOutcome::Unknown
        );
        fs::write(tmp.path().join("verify.exit"), "1").unwrap();
        assert_eq!(
            load_legacy_stamp_status(tmp.path()).unwrap().outcome,
            VerifyOutcome::Failed
        );

        // collect_evidences_from_events: finished then late started must not overwrite exit/ended_at.
        let fin_ev = sample_event(
            "r",
            "e-fin",
            "verify.finished",
            json!({"verification_id": "vc", "exit_code": 0, "ended_at": ts(20), "root_id": "r1", "command_summary": "cargo test"}),
        );
        let late_start = sample_event(
            "r",
            "e-start",
            "verify.started",
            json!({"verification_id": "vc", "exit_code": null, "ended_at": null, "started_at": ts(10), "root_id": "r1"}),
        );
        let (evs, d) = collect_evidences_from_events(&[fin_ev.clone(), late_start]);
        assert!(d.is_empty(), "{d:?}");
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].exit_code, Some(0));
        assert_eq!(evs[0].ended_at.as_deref(), Some(ts(20).as_str()));

        let conflict_fin = sample_event(
            "r",
            "e-fin2",
            "verify.finished",
            json!({"verification_id": "vc", "exit_code": 3, "ended_at": ts(21)}),
        );
        let (_, d2) = collect_evidences_from_events(&[fin_ev, conflict_fin]);
        assert!(d2.iter().any(|x| x.code == "exit_code_conflict"));
    }

    #[test]
    fn manifest_ref_skips_directory_scan() {
        let tmp = tempfile::tempdir().unwrap();
        write_at(tmp.path(), "should_not_appear.txt", "x");
        let opts = CaptureOptions {
            manifest_ref: Some("git-tree:deadbeef".into()),
            ..Default::default()
        };
        let (m, comp, diags) = capture_snapshot(tmp.path(), &opts).unwrap();
        assert_eq!(m.root_kind, RootKind::ManifestRef);
        assert_eq!(m.manifest_ref.as_deref(), Some("git-tree:deadbeef"));
        assert!(m.entries.is_empty());
        assert_eq!(comp, Completeness::Complete);
        assert!(diags.is_empty());
        assert!(
            m.coverage
                .uncovered_notes
                .iter()
                .any(|n| n.contains("未扫描本地可变目录"))
        );
        let base = compute_manifest_digest("default", "v1", None, &[]);
        let mut buf = Vec::new();
        push_lp(&mut buf, &base);
        push_lp(&mut buf, "git-tree:deadbeef");
        assert_eq!(m.manifest_digest, sha256_hex_bytes(&buf));
    }

    #[test]
    fn capture_point_str_and_from_str() {
        for (p, s) in [
            (CapturePoint::Baseline, "baseline"),
            (CapturePoint::Integrated, "integrated"),
            (CapturePoint::VerifyBefore, "verify_before"),
            (CapturePoint::VerifyAfter, "verify_after"),
            (CapturePoint::Final, "final"),
        ] {
            assert_eq!(p.as_str(), s);
            assert_eq!(s.parse::<CapturePoint>().unwrap(), p);
        }
        assert!("bogus".parse::<CapturePoint>().is_err());
    }

    #[test]
    fn r01_manifest_ref_change_is_detected_in_diff_and_status() {
        let tmp = tempfile::tempdir().unwrap();
        let mk = |id: &str, r: &str, point: CapturePoint, st: i64, en: i64| {
            let opts = CaptureOptions {
                point,
                snapshot_id: Some(id.to_string()),
                manifest_ref: Some(r.to_string()),
                ..Default::default()
            };
            let (mut m, comp, _) = capture_snapshot(tmp.path(), &opts).unwrap();
            assert_eq!(comp, Completeness::Complete);
            m.scan_started_at = ts(st);
            m.scan_ended_at = ts(en);
            m
        };
        let s_from = mk("before", "sha256:A", CapturePoint::VerifyBefore, 0, 1);
        let mut s_to = mk("after", "sha256:B", CapturePoint::VerifyAfter, 5, 6);
        let fin = mk("final", "sha256:B", CapturePoint::Final, 7, 8);
        s_to.root_id = s_from.root_id.clone();

        let (d, _, _) = diff_snapshots(&s_from, &s_to, None, None, &[]);
        assert!(
            d.modified.iter().any(|i| i.path == "<manifest_ref>"),
            "{d:?}"
        );
        assert!(d.net_changes.iter().any(|p| p == "<manifest_ref>"));

        let ev = VerificationEvidence {
            verification_id: "v-mref".into(),
            exit_code: Some(0),
            explicit_status: None,
            started_at: Some(ts(2)),
            ended_at: Some(ts(4)),
            root_id: s_from.root_id.clone(),
            workspace_id: None,
            scope_version: s_from.scope_version.clone(),
            input_paths: Some(vec!["src".into()]),
            before_snapshot_id: Some("before".into()),
            after_snapshot_id: Some("after".into()),
            contract_digest: None,
            ..good_evidence()
        };
        let mut snaps = BTreeMap::new();
        snaps.insert("before".to_string(), s_from.clone());
        snaps.insert("after".to_string(), s_to.clone());
        let (st, _, _) = evaluate_verifications(&[ev], &snaps, None, Some(&fin), None, None, None);
        assert_eq!(st[0].freshness, VerifyFreshness::Stale, "{st:?}");
        assert!(st[0].changed_paths.contains(&"<manifest_ref>".to_string()));

        // root_kind mismatch (ManifestRef vs Git) is incomparable, never Stale via manifest_ref.
        let mut dir_snap = s_to.clone();
        dir_snap.root_kind = RootKind::Git;
        dir_snap.manifest_ref = None;
        let ev_mixed = VerificationEvidence {
            before_snapshot_id: Some("before".into()),
            after_snapshot_id: Some("mixed-after".into()),
            ..st_ev_root(&s_from.root_id)
        };
        let mut mixed_map = snaps.clone();
        mixed_map.insert("mixed-after".into(), dir_snap);
        let (st_mixed, _, _) =
            evaluate_verifications(&[ev_mixed], &mixed_map, None, Some(&fin), None, None, None);
        assert_eq!(st_mixed[0].freshness, VerifyFreshness::Unknown);
        assert!(st_mixed[0].stale_reasons.is_empty());
    }

    fn st_ev_root(root_id: &str) -> VerificationEvidence {
        VerificationEvidence {
            root_id: root_id.to_string(),
            ..good_evidence()
        }
    }

    #[test]
    fn r02_outcome_requires_ended_at_and_interrupted_nonzero_is_failed() {
        let (snaps, fin) = eval_fixture();
        let baseline = snaps.get("before").unwrap().clone();

        let mut no_end = good_evidence();
        no_end.ended_at = None;
        let mut bad_end = good_evidence();
        bad_end.ended_at = Some("not-rfc3339".into());
        let mut inter2 = good_evidence();
        inter2.explicit_status = Some("interrupted".into());
        inter2.exit_code = Some(2);
        let mut inter0 = good_evidence();
        inter0.explicit_status = Some("interrupted".into());
        inter0.exit_code = Some(0);
        let mut intern = good_evidence();
        intern.explicit_status = Some("interrupted".into());
        intern.exit_code = None;
        let (st, _, _) = evaluate_verifications(
            &[no_end, bad_end, inter2, inter0, intern],
            &snaps,
            Some(&baseline),
            Some(&fin),
            Some("c1"),
            None,
            None,
        );
        assert_eq!(st[0].outcome, VerifyOutcome::Unknown);
        assert!(
            st[0]
                .diagnostics
                .iter()
                .any(|d| d.code == "missing_ended_at_for_pass")
        );
        assert_eq!(st[1].outcome, VerifyOutcome::Unknown);
        assert_eq!(st[2].outcome, VerifyOutcome::Failed);
        assert_eq!(st[3].outcome, VerifyOutcome::Unknown);
        assert_eq!(st[4].outcome, VerifyOutcome::Unknown);

        // verify.started carrying exit_code=0 and ended_at must ignore both and emit diagnostic.
        let start_ev = sample_event(
            "r",
            "es-bad",
            "verify.started",
            json!({
                "verification_id": "v-start-bad",
                "exit_code": 0,
                "ended_at": ts(20),
                "started_at": ts(10),
                "root_id": "root-int"
            }),
        );
        let (evs, diags) = collect_evidences_from_events(&[start_ev]);
        assert!(
            diags
                .iter()
                .any(|d| d.code == "started_with_terminal_field"),
            "{diags:?}"
        );
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].exit_code, None);
        assert_eq!(evs[0].ended_at, None);
        let (st_s, _, _) =
            evaluate_verifications(&evs, &BTreeMap::new(), None, None, None, None, None);
        assert_eq!(st_s[0].outcome, VerifyOutcome::Unknown);

        // R-06: public find_sensitive_key is callable from other modules and case-insensitive.
        assert_eq!(
            find_sensitive_key(&json!({"outer": [{"API_KEY": "x"}]})),
            Some("API_KEY".to_string())
        );
        assert_eq!(find_sensitive_key(&json!({"safe": 1})), None);
    }

    #[test]
    fn r03_cross_root_before_after_never_fabricates_stale() {
        let b = make_snap(
            "b-r1",
            "r1",
            None,
            CapturePoint::VerifyBefore,
            &ts(0),
            &ts(1),
            vec![make_entry(
                "same.txt",
                EntryKind::File,
                Some("v1"),
                0o644,
                false,
            )],
        );
        let mut a = make_snap(
            "a-r2",
            "r2",
            None,
            CapturePoint::VerifyAfter,
            &ts(5),
            &ts(6),
            vec![make_entry(
                "same.txt",
                EntryKind::File,
                Some("v2"),
                0o644,
                false,
            )],
        );
        let mut f = make_snap(
            "f-r1",
            "r1",
            None,
            CapturePoint::Final,
            &ts(7),
            &ts(8),
            vec![make_entry(
                "same.txt",
                EntryKind::File,
                Some("v1"),
                0o644,
                false,
            )],
        );
        let ev = VerificationEvidence {
            verification_id: "v-cross".into(),
            root_id: "r1".into(),
            workspace_id: None,
            input_paths: Some(vec!["same.txt".into()]),
            before_snapshot_id: Some("b-r1".into()),
            after_snapshot_id: Some("a-r2".into()),
            ..good_evidence()
        };
        let mut snaps = BTreeMap::new();
        snaps.insert("b-r1".to_string(), b.clone());
        snaps.insert("a-r2".to_string(), a.clone());
        let (st, _, _) = evaluate_verifications(
            std::slice::from_ref(&ev),
            &snaps,
            None,
            Some(&f),
            None,
            None,
            None,
        );
        assert_eq!(st[0].freshness, VerifyFreshness::Unknown, "{st:?}");
        assert!(st[0].stale_reasons.is_empty());
        assert!(!st[0].unknown_reasons.is_empty());
        assert!(st[0].changed_paths.is_empty());

        // Cross-workspace after vs final must also not fabricate stale.
        a.root_id = "r1".into();
        a.entries[0].worktree_sha256 = b.entries[0].worktree_sha256.clone();
        f.workspace_id = Some("ws-other".into());
        snaps.insert("a-r2".to_string(), a);
        let (st_af, _, _) = evaluate_verifications(&[ev], &snaps, None, Some(&f), None, None, None);
        assert_eq!(st_af[0].freshness, VerifyFreshness::Unknown);
        assert!(st_af[0].stale_reasons.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn r04_git_subcommand_failure_records_gap_and_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        git_ok(root, &["init", "-q"]);
        write_at(root, "a.txt", "hello\n");
        git_commit_all(root);

        // Corrupt .git/index: rev-parse and is_git_root still succeed, while git ls-files fails (exit 128).
        fs::write(root.join(".git/index"), b"BADINDEXCORRUPT0123456789").unwrap();
        let (m, comp, diags) = capture_snapshot(root, &CaptureOptions::default()).unwrap();
        assert_eq!(m.root_kind, RootKind::Git);
        assert_eq!(comp, Completeness::Partial, "gaps={:?}", m.gaps);
        assert!(
            m.gaps.iter().any(|g| g.code == "git_command_error"),
            "{:?}",
            m.gaps
        );
        assert!(diags.iter().any(|d| d.code == "git_command_error"));
        assert!(
            !m.gaps
                .iter()
                .any(|g| g.code == "git_command_error" && g.message.contains("rev-parse"))
        );
    }

    #[test]
    fn r05_missing_hash_is_incomparable_and_unknown_not_modified_or_stale() {
        let b = make_snap(
            "before",
            "root-int",
            Some("ws-int"),
            CapturePoint::VerifyBefore,
            &ts(0),
            &ts(5),
            vec![make_entry(
                "src/a.rs",
                EntryKind::File,
                Some("v1"),
                0o644,
                false,
            )],
        );
        let mut a = make_snap(
            "after",
            "root-int",
            Some("ws-int"),
            CapturePoint::VerifyAfter,
            &ts(20),
            &ts(25),
            vec![make_entry("src/a.rs", EntryKind::File, None, 0o644, false)],
        );
        a.gaps.push(SnapshotGap {
            code: "file_too_large".into(),
            path: Some("src/a.rs".into()),
            message: "file exceeds limit".into(),
        });
        let fin = make_snap(
            "final",
            "root-int",
            Some("ws-int"),
            CapturePoint::Final,
            &ts(30),
            &ts(31),
            vec![make_entry(
                "src/a.rs",
                EntryKind::File,
                Some("v1"),
                0o644,
                false,
            )],
        );

        let (d, comp, _) = diff_snapshots(&b, &a, None, None, &[]);
        assert_eq!(comp, Completeness::Partial);
        assert!(!d.incomparable.is_empty());
        assert!(
            d.modified.is_empty(),
            "missing hash must not be modified: {:?}",
            d.modified
        );

        // Also reverse direction: None on before, Some on after.
        let (d_rev, _, _) = diff_snapshots(&a, &b, None, None, &[]);
        assert!(
            d_rev.modified.is_empty(),
            "None->Some missing hash must not be modified"
        );

        let mut ev = good_evidence();
        ev.input_paths = Some(vec!["src/a.rs".into()]);
        let mut snaps = BTreeMap::new();
        snaps.insert("before".to_string(), b);
        snaps.insert("after".to_string(), a);
        let (st, _, _) = evaluate_verifications(&[ev], &snaps, None, Some(&fin), None, None, None);
        assert_eq!(st[0].freshness, VerifyFreshness::Unknown, "{st:?}");
        assert!(st[0].stale_reasons.is_empty());
    }

    #[test]
    fn input_paths_outside_snapshot_coverage_is_unknown_and_stale_keeps_priority() {
        let (snaps, fin) = eval_fixture();
        let run = |ev: &VerificationEvidence,
                   s: &BTreeMap<String, SnapshotManifest>,
                   f: &SnapshotManifest| {
            evaluate_verifications(
                std::slice::from_ref(ev),
                s,
                Some(f),
                Some(f),
                Some("c1"),
                None,
                None,
            )
            .0
            .remove(0)
        };

        // Covered input stays Current.
        let mut ev = good_evidence();
        ev.input_paths = Some(vec!["src/a.rs".into()]);
        let st = run(&ev, &snaps, &fin);
        assert_eq!(st.freshness, VerifyFreshness::Current, "{st:?}");

        // Default excludes (.git/.preen) leave input uncovered in before/after/final.
        ev.input_paths = Some(vec![".git/config".into(), ".preen/state.json".into()]);
        let st = run(&ev, &snaps, &fin);
        assert_eq!(st.freshness, VerifyFreshness::Unknown, "{st:?}");
        assert!(st.stale_reasons.is_empty());
        for label in ["before", "after", "final"] {
            assert!(
                st.unknown_reasons
                    .iter()
                    .any(|r| r.contains(label) && r.contains("input_paths")),
                "{st:?}"
            );
        }
        assert!(
            st.diagnostics
                .iter()
                .any(|d| d.code == "unknown_freshness_scope")
        );

        // Custom exclude in one snapshot and include miss both make freshness Unknown.
        let mut s_ex = snaps.clone();
        s_ex.get_mut("after")
            .unwrap()
            .exclude_rules
            .push("src".into());
        ev.input_paths = Some(vec!["src/a.rs".into()]);
        let st = run(&ev, &s_ex, &fin);
        assert_eq!(st.freshness, VerifyFreshness::Unknown, "{st:?}");

        let mut fin_inc = fin.clone();
        fin_inc.include_rules = vec!["docs".into()];
        let st = run(&ev, &snaps, &fin_inc);
        assert_eq!(st.freshness, VerifyFreshness::Unknown, "{st:?}");

        // Directory input covered by directory include rule, partially covered by single file rule.
        ev.input_paths = Some(vec!["src".into()]);
        let mut s_dir_ok = snaps.clone();
        s_dir_ok.get_mut("before").unwrap().include_rules = vec!["src".into()];
        let st = run(&ev, &s_dir_ok, &fin);
        assert_eq!(st.freshness, VerifyFreshness::Current, "{st:?}");
        let mut s_dir_partial = snaps.clone();
        s_dir_partial.get_mut("before").unwrap().include_rules = vec!["src/a.rs".into()];
        let st = run(&ev, &s_dir_partial, &fin);
        assert_eq!(st.freshness, VerifyFreshness::Unknown, "{st:?}");

        // Stale takes priority over uncovered input_paths Unknown.
        ev.input_paths = Some(vec!["src/a.rs".into(), ".git/config".into()]);
        let mut fin_mod = fin.clone();
        fin_mod.entries[0].worktree_sha256 = Some(sha256_hex_bytes(b"changed"));
        let st = run(&ev, &snaps, &fin_mod);
        assert_eq!(st.freshness, VerifyFreshness::Stale, "{st:?}");
        assert!(!st.unknown_reasons.is_empty());

        // ManifestRef snapshots use manifest_ref comparison, not local exclude/include rules.
        ev.input_paths = Some(vec![".git/config".into()]);
        let mut m_snaps = snaps.clone();
        for s in m_snaps.values_mut() {
            s.root_kind = RootKind::ManifestRef;
        }
        let mut m_fin = fin.clone();
        m_fin.root_kind = RootKind::ManifestRef;
        let st = run(&ev, &m_snaps, &m_fin);
        assert_eq!(st.freshness, VerifyFreshness::Current, "{st:?}");
    }

    #[test]
    fn input_coverage_dir_child_excludes_and_missing_file_entries() {
        let (snaps, fin) = eval_fixture();
        let before = snaps.get("before").unwrap();
        assert_eq!(
            input_coverage_gaps(before, &["src".to_string()]),
            Vec::<String>::new()
        );

        // Child directory exclude under src makes directory input uncovered.
        let mut dir_ex = before.clone();
        dir_ex.exclude_rules.push("src/secret".into());
        assert_eq!(
            input_coverage_gaps(&dir_ex, &["src".to_string()]),
            vec!["src".to_string()]
        );

        // Glob exclude under src (literal prefix overlap) also makes directory input uncovered.
        dir_ex.exclude_rules = vec![".git".into(), "src/*.tmp".into()];
        assert_eq!(
            input_coverage_gaps(&dir_ex, &["src".to_string()]),
            vec!["src".to_string()]
        );

        // Unrelated exclude (outside src) does not taint directory input or explicit file input.
        dir_ex.exclude_rules = vec!["docs/secret".into(), "src2/*.tmp".into()];
        assert_eq!(
            input_coverage_gaps(&dir_ex, &["src".to_string(), "src/a.rs".to_string()]),
            Vec::<String>::new()
        );

        // Unrelated exclude does not taint an explicit file that has a comparable entry.
        assert_eq!(
            input_coverage_gaps(&dir_ex, &["src/a.rs".to_string()]),
            Vec::<String>::new()
        );

        // Explicit file with no comparable entry (e.g. Git ignored) is conservatively uncovered.
        assert_eq!(
            input_coverage_gaps(&dir_ex, &["src/missing.rs".to_string()]),
            vec!["src/missing.rs".to_string()]
        );

        // End-to-end: directory input with child exclude yields Unknown, while explicit covered
        // file input stays Current; stale still wins over coverage Unknown.
        let mut run_ev = good_evidence();
        let run_with = |ev: &VerificationEvidence, after: &SnapshotManifest| {
            let mut map = snaps.clone();
            map.insert("after".to_string(), after.clone());
            evaluate_verifications(
                std::slice::from_ref(ev),
                &map,
                Some(snaps.get("before").unwrap()),
                Some(&fin),
                Some("c1"),
                None,
                None,
            )
            .0
            .remove(0)
        };
        run_ev.input_paths = Some(vec!["src".into()]);
        let mut after_ex = snaps.get("after").unwrap().clone();
        after_ex.exclude_rules.push("src/secret".into());
        let st = run_with(&run_ev, &after_ex);
        assert_eq!(st.freshness, VerifyFreshness::Unknown, "{st:?}");
        assert!(st.stale_reasons.is_empty());

        run_ev.input_paths = Some(vec!["src/a.rs".into()]);
        let st = run_with(&run_ev, &after_ex);
        assert_eq!(st.freshness, VerifyFreshness::Current, "{st:?}");

        run_ev.input_paths = Some(vec!["src/secret/new.rs".into()]);
        let st = run_with(&run_ev, &after_ex);
        assert_eq!(st.freshness, VerifyFreshness::Unknown, "{st:?}");

        // Real Git capture omits ignored files, which must surface as coverage gaps.
        let tmp = tempfile::tempdir().unwrap();
        git_ok(tmp.path(), &["init", "-q"]);
        write_at(tmp.path(), ".gitignore", "ignored.log\n");
        write_at(tmp.path(), "src/a.rs", "fn main() {}\n");
        write_at(tmp.path(), "ignored.log", "secret\n");
        git_commit_all(tmp.path());
        let (m, _, _) = capture_snapshot(tmp.path(), &CaptureOptions::default()).unwrap();
        assert!(find_entry(&m, "ignored.log").is_none());
        assert_eq!(
            input_coverage_gaps(&m, &["ignored.log".into(), "src/a.rs".into()]),
            vec!["ignored.log".to_string()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn r07_non_utf8_filename_records_gap_and_partial_no_collision() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let tmp = tempfile::tempdir().unwrap();
        // macOS APFS rejects non-UTF-8 filenames; only run where the fs accepts them.
        let probe = tmp.path().join(OsStr::from_bytes(b"probe\x80"));
        if fs::write(&probe, b"data").is_err() {
            return;
        }
        fs::remove_file(&probe).unwrap();
        for raw in [b"bad\x80".as_slice(), b"bad\x81".as_slice()] {
            let p = tmp.path().join(OsStr::from_bytes(raw));
            fs::write(&p, b"data").unwrap();
        }
        write_at(tmp.path(), "ok.txt", "fine");

        let (m, comp, _) = capture_snapshot(tmp.path(), &CaptureOptions::default()).unwrap();
        assert_eq!(comp, Completeness::Partial);
        let ng = m.gaps.iter().filter(|g| g.code == "non_utf8_path").count();
        assert!(ng >= 2, "expected non_utf8_path gaps: {:?}", m.gaps);
        assert!(find_entry(&m, "ok.txt").is_some());
        let unique: BTreeSet<&str> = m.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(
            unique.len(),
            m.entries.len(),
            "entries must not have collapsed duplicates"
        );
        assert!(m.entries.iter().all(|e| !e.path.contains('\u{FFFD}')));

        // Git path: untracked non-UTF-8 filenames must also record gaps instead of lossy folding.
        let gtmp = tempfile::tempdir().unwrap();
        git_ok(gtmp.path(), &["init", "-q"]);
        for raw in [b"gitbad\x80".as_slice(), b"gitbad\x81".as_slice()] {
            fs::write(gtmp.path().join(OsStr::from_bytes(raw)), b"gdata").unwrap();
        }
        let (gm, gcomp, _) = capture_snapshot(gtmp.path(), &CaptureOptions::default()).unwrap();
        assert_eq!(gcomp, Completeness::Partial, "gaps={:?}", gm.gaps);
        assert!(gm.gaps.iter().any(|g| g.code == "non_utf8_path"));
        let gunique: BTreeSet<&str> = gm.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(gunique.len(), gm.entries.len());
    }
}
