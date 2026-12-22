//! Deterministic Stage DAG Workflow Engine, Multi-Agent Transpiler, and Pluggable Execution Bridge.
//!
//! Unifies two core developer scenarios in a zero-daemon architecture:
//! 1. **Standard Software Delivery SOP** (`Requirement Discussion -> Spec Document -> Code Dev ->
//!    Test Verification Loop -> Delivery Summary`) with strict file-contract & command exit-code gates.
//! 2. **Deterministic Multi-Agent Routing** (`fast -> omp deepseek-flash`, `design -> antigravity`,
//!    `code -> codex`) decoupled from specific orchestrators via `WorkflowBackendKind` (`DirectCli`
//!    built-in runner, `HostNative` JS/YAML export, or `CustomBridge` e.g. Orca).

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    adapters::adapter_for,
    core::{
        agent_manager::{AgentInventorySnapshot, ManagedAgentId, build_augmented_path_env},
        model::AgentId,
        provider_quota::{
            ModelConfig, ProviderConfig, QuotaLedger, ResolvedRoute, RoutingPolicyConfig,
            WorkflowBackendKind, resolve_role_route,
        },
    },
    i18n::Language,
    platform::{
        PreenPaths, acquire_exclusive_file_lock, atomic_write_str, atomic_write_with_backup,
        configure_hidden_process, remove_entry_no_follow, run_command_with_timeout,
        validate_safe_slug,
    },
};

fn default_max_retries() -> u8 {
    3
}

///Declarative entry inside `[workflows.<id>]` in `preen.toml` tracking target client bindings.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRegistryEntry {
    /// Relative filename inside `~/.agents/workflows/<id>.toml` or custom path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// Enabled host AI clients where Preen compiles & mounts the native trigger (`/flow-<id>`).
    #[serde(default)]
    pub agents: BTreeSet<AgentId>,
    /// Also expose as a universal manual-invoke `SKILL.md` inside `~/.agents/skills/flow-<id>/`.
    #[serde(default)]
    pub universal: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Ledger record in `state.json` tracking compiled workflow trigger artifacts written by Preen.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ManagedWorkflowRecord {
    pub artifact_path: PathBuf,
    pub format: String,
    pub content_hash: String,
    pub updated_at: DateTime<Utc>,
}

/// Execution semantics of a single node inside a Stage DAG workflow (`~/.agents/workflows/<id>.toml`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStageKind {
    /// Complexity triage branch: lightweight tasks answer via `role = "fast"` & exit early.
    Triage,
    /// Multi-turn interactive discussion in the current host chat (forbids premature code edits).
    Interactive,
    /// Delegated execution step routed deterministically via `role` (e.g. `design`, `code`, `fast`).
    #[default]
    Task,
    /// Deterministic shell / test command gate (`exit 0` passes; non-zero loops back to `on_fail_goto`).
    Verify,
}

impl WorkflowStageKind {
    pub const ALL: [Self; 4] = [Self::Triage, Self::Interactive, Self::Task, Self::Verify];

    pub const fn index(self) -> usize {
        match self {
            Self::Triage => 0,
            Self::Interactive => 1,
            Self::Task => 2,
            Self::Verify => 3,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::Interactive => "interactive",
            Self::Task => "task",
            Self::Verify => "verify",
        }
    }

    pub const fn label_localized(self, lang: Language) -> &'static str {
        match self {
            Self::Triage => lang.tr("意图分流", "Triage Branch"),
            Self::Interactive => lang.tr("需求探讨", "Interactive Discuss"),
            Self::Task => lang.tr("代理执行", "Agent Task"),
            Self::Verify => lang.tr("测试门禁", "Verify Gate"),
        }
    }
}

/// Deterministic conditional transition rule evaluated after a stage's exit gates pass.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkflowTransition {
    /// Workspace-relative artifact file (supports `{{slug}}`) to inspect.
    pub match_file: String,
    /// Line pattern (`"COMPLEXITY: S"` or `"^COMPLEXITY:\\s*S$"`, supports `|` alternation).
    pub match_pattern: String,
    /// Target stage ID to jump to when `match_file` contains a matching line.
    pub goto: String,
}

/// Single stage node in a Preen Stage DAG workflow (`~/.agents/workflows/<id>.toml`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStage {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub kind: WorkflowStageKind,
    /// Semantic routing role (`"fast"`, `"design"`, `"code"`, `"review"`), resolved dynamically!
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Optional explicit agent pin overriding `role` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_agent: Option<ManagedAgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_model: Option<String>,
    /// Prompt / SOP instruction for this stage (supports `{{task}}` and `{{slug}}` placeholders).
    #[serde(default)]
    pub instruction: String,
    /// Required upstream artifact paths that must exist before this stage starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    /// Expected output artifact files that must exist and be non-empty before advancing past this stage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    /// Deterministic verification command (for `Verify` stages or post-stage checks, e.g. `"cargo test"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_command: Option<String>,
    /// Target stage ID to jump back to when `check_command` fails.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_fail_goto: Option<String>,
    /// Conditional forward/branch transitions evaluated in order after exit gates pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<WorkflowTransition>,
    /// Optional unconditional next stage ID overriding linear `idx + 1` progression.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_stage: Option<String>,
    #[serde(default = "default_max_retries")]
    pub max_retries: u8,
    /// Pause after stage completion until human approval (`preen flow approve`) is recorded.
    #[serde(default)]
    pub require_approval: bool,
    /// Request isolated Git worktree execution when dispatched via `DirectCli`, `HostNative`, or `CustomBridge`.
    #[serde(default)]
    pub worktree_isolation: bool,
}

/// Complete Stage DAG definition stored at `~/.agents/workflows/<id>.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub stages: Vec<WorkflowStage>,
}

impl WorkflowDefinition {
    pub fn validate(&self) -> Result<()> {
        validate_safe_slug(&self.id)?;
        if self.stages.is_empty() {
            bail!("工作流 `{}` 至少需要包含 1 个阶段节点", self.id);
        }
        let mut seen = BTreeSet::new();
        for stage in &self.stages {
            validate_safe_slug(&stage.id)?;
            if !seen.insert(stage.id.clone()) {
                bail!("工作流 `{}` 存在重复的阶段 ID `{}`", self.id, stage.id);
            }
            for raw_in in &stage.inputs {
                validate_workflow_artifact_template(&self.id, &stage.id, "inputs", raw_in)?;
            }
            for raw_out in &stage.outputs {
                validate_workflow_artifact_template(&self.id, &stage.id, "outputs", raw_out)?;
            }
            for tr in &stage.transitions {
                validate_workflow_artifact_template(
                    &self.id,
                    &stage.id,
                    "transitions.match_file",
                    &tr.match_file,
                )?;
                if tr.match_pattern.trim().is_empty() {
                    bail!(
                        "工作流 `{}` 阶段 `{}` 的 `transitions.match_pattern` 不能为空",
                        self.id,
                        stage.id
                    );
                }
            }
            if let Some(ref cmd) = stage.check_command
                && cmd.contains("{{task}}")
            {
                bail!(
                    "工作流 `{}` 阶段 `{}` 的 `check_command` 禁止直接拼接自由文本 `{{{{task}}}}`（请改读环境变量 `$PREEN_FLOW_TASK`）",
                    self.id,
                    stage.id
                );
            }
        }
        for stage in &self.stages {
            if let Some(ref target) = stage.on_fail_goto
                && !seen.contains(target)
            {
                bail!("阶段 `{}` 的失败回跳目标 `{target}` 不存在", stage.id);
            }
            if let Some(ref next_id) = stage.next_stage
                && !seen.contains(next_id)
            {
                bail!(
                    "阶段 `{}` 的 `next_stage` 目标 `{next_id}` 不存在",
                    stage.id
                );
            }
            for tr in &stage.transitions {
                if !seen.contains(&tr.goto) {
                    bail!("阶段 `{}` 的条件路由目标 `{}` 不存在", stage.id, tr.goto);
                }
            }
        }
        Ok(())
    }

    /// True if all executable stages operate on the ambient host without pinning multiple distinct CLIs.
    pub fn is_single_host_compatible(&self) -> bool {
        let pinned: BTreeSet<_> = self.stages.iter().filter_map(|s| s.pinned_agent).collect();
        pinned.len() <= 1 && self.stages.iter().all(|s| s.role.is_none())
    }
}

/// Resolves the TOML file path on disk for `workflow_id`, strictly confining any custom `file`
/// attribute inside `paths.workflows_store_dir()` to prevent path-traversal file reads/deletions.
pub fn workflow_toml_path(
    paths: &PreenPaths,
    workflow_id: &str,
    reg_entry: Option<&WorkflowRegistryEntry>,
) -> PathBuf {
    let store_dir = paths.workflows_store_dir();
    if let Some(custom_file) = reg_entry.and_then(|e| e.file.as_deref()) {
        let trimmed = custom_file.trim();
        let p = Path::new(trimmed);
        let safe_rel = !trimmed.is_empty()
            && !p.is_absolute()
            && !trimmed.contains(['/', '\\'])
            && trimmed.ends_with(".toml")
            && !p.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            });
        if safe_rel {
            return store_dir.join(trimmed);
        }
    }
    store_dir.join(format!("{workflow_id}.toml"))
}

pub fn save_workflow_definition(paths: &PreenPaths, def: &WorkflowDefinition) -> Result<PathBuf> {
    def.validate()?;
    let store_dir = paths.workflows_store_dir();
    fs::create_dir_all(&store_dir)
        .with_context(|| format!("创建工作流目录失败：{}", store_dir.display()))?;
    let target = store_dir.join(format!("{}.toml", def.id));
    let body = toml::to_string_pretty(def).context("序列化工作流 TOML 失败")?;
    atomic_write_str(&target, &body)?;
    Ok(target)
}

pub fn load_workflow_definition(
    paths: &PreenPaths,
    workflow_id: &str,
    reg_entry: Option<&WorkflowRegistryEntry>,
) -> Result<WorkflowDefinition> {
    validate_safe_slug(workflow_id)?;
    let path = workflow_toml_path(paths, workflow_id, reg_entry);
    let raw = fs::read_to_string(&path)
        .with_context(|| format!("读取工作流定义失败：{}", path.display()))?;
    let def: WorkflowDefinition = toml::from_str(&raw)
        .with_context(|| format!("解析工作流 TOML 失败：{}", path.display()))?;
    def.validate()?;
    Ok(def)
}

/// Discovers all valid `*.toml` workflow definitions inside `~/.agents/workflows/`.
pub fn scan_workflows_store(paths: &PreenPaths) -> Vec<WorkflowDefinition> {
    let dir = paths.workflows_store_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(def) = toml::from_str::<WorkflowDefinition>(&raw)
            && def.validate().is_ok()
        {
            out.push(def);
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// Creates a minimal, valid single-stage workflow definition without opinionated vendor presets.
pub fn new_blank_workflow_definition(
    id: &str,
    name: &str,
    description: &str,
    tags: Vec<String>,
) -> Result<WorkflowDefinition> {
    validate_safe_slug(id)?;
    let clean_name = if name.trim().is_empty() {
        id.to_string()
    } else {
        name.trim().to_string()
    };
    let clean_desc = if description.trim().is_empty() {
        clean_name.clone()
    } else {
        description.trim().to_string()
    };
    let def = WorkflowDefinition {
        id: id.to_string(),
        name: clean_name,
        description: clean_desc,
        tags,
        stages: vec![WorkflowStage {
            id: "step-1".into(),
            title: "Stage 1".into(),
            kind: WorkflowStageKind::Task,
            role: None,
            pinned_agent: None,
            pinned_model: None,
            instruction: "Execute task: {{task}}".into(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            check_command: None,
            on_fail_goto: None,
            transitions: Vec::new(),
            next_stage: None,
            max_retries: 3,
            require_approval: false,
            worktree_isolation: false,
        }],
    };
    def.validate()?;
    Ok(def)
}

/// Exports a validated `WorkflowDefinition` as pretty-printed TOML to `dest_path`.
pub fn export_workflow_toml_file(def: &WorkflowDefinition, dest_path: &Path) -> Result<PathBuf> {
    def.validate()?;
    let target = if dest_path.extension().is_none() {
        dest_path.with_extension("toml")
    } else {
        dest_path.to_path_buf()
    };
    let body = toml::to_string_pretty(def).context("序列化工作流 TOML 失败")?;
    atomic_write_str(&target, &body)?;
    Ok(target)
}

/// Imports and validates an external `.toml` workflow file into `~/.agents/workflows/<id>.toml`.
pub fn import_workflow_toml_file(
    paths: &PreenPaths,
    source_path: &Path,
) -> Result<(WorkflowDefinition, PathBuf)> {
    let raw = fs::read_to_string(source_path)
        .with_context(|| format!("读取工作流文件失败：{}", source_path.display()))?;
    let def: WorkflowDefinition = toml::from_str(&raw)
        .with_context(|| format!("解析工作流 TOML 失败：{}", source_path.display()))?;
    let saved = save_workflow_definition(paths, &def)?;
    Ok((def, saved))
}

/// Unmounts a workflow from all compiled client targets, removes its registry/ledger entries,
/// and deletes its `.toml` definition file when `purge_toml` is true.
#[allow(clippy::too_many_arguments)]
pub fn delete_managed_workflow(
    paths: &PreenPaths,
    workflow_id: &str,
    workflows_reg: &mut BTreeMap<String, WorkflowRegistryEntry>,
    managed_workflows: &mut BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
    backend: WorkflowBackendKind,
    backup_retention: usize,
    purge_toml: bool,
) -> Result<()> {
    validate_safe_slug(workflow_id)?;
    let existing_entry = workflows_reg.get(workflow_id).cloned().unwrap_or_default();
    let toml_path = workflow_toml_path(paths, workflow_id, Some(&existing_entry));
    let def =
        load_workflow_definition(paths, workflow_id, Some(&existing_entry)).unwrap_or_else(|_| {
            WorkflowDefinition {
                id: workflow_id.to_string(),
                name: workflow_id.to_string(),
                description: String::new(),
                tags: Vec::new(),
                stages: vec![WorkflowStage {
                    id: "cleanup".into(),
                    title: "Cleanup".into(),
                    kind: WorkflowStageKind::Task,
                    role: None,
                    pinned_agent: None,
                    pinned_model: None,
                    instruction: String::new(),
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    check_command: None,
                    on_fail_goto: None,
                    transitions: Vec::new(),
                    next_stage: None,
                    max_retries: 1,
                    require_approval: false,
                    worktree_isolation: false,
                }],
            }
        });

    let mut unmount_entry = existing_entry;
    let mut targets_to_clean: BTreeSet<AgentId> = unmount_entry.agents.iter().copied().collect();
    for (agent, map) in managed_workflows.iter() {
        if map.contains_key(workflow_id) {
            targets_to_clean.insert(*agent);
        }
    }
    for agent in targets_to_clean {
        let _ = set_workflow_agent_enabled(
            paths,
            &def,
            &mut unmount_entry,
            managed_workflows,
            backend,
            backup_retention,
            agent,
            false,
        );
    }
    workflows_reg.remove(workflow_id);
    if purge_toml && toml_path.exists() {
        remove_entry_no_follow(&toml_path)?;
    }
    Ok(())
}

// =============================================================================
// Project-Local Deterministic State Machine (`.preen/flow/<slug>/state.json`)
// =============================================================================

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowRunStatus {
    Running,
    AwaitingApproval,
    BlockedGate,
    Completed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FlowRunState {
    pub workflow_id: String,
    pub slug: String,
    pub task: String,
    pub current_stage_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_stage_id: Option<String>,
    pub status: FlowRunStatus,
    pub approved_stages: BTreeSet<String>,
    pub retry_counts: BTreeMap<String, u8>,
    /// SHA-256 hashes of finalized upstream stage outputs (e.g. `01-design.md`, `verify.sh`)
    /// locked against downstream tampering or deletion by coding sub-agents.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub locked_artifact_hashes: BTreeMap<String, String>,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gate_error: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ActiveFlowRunSummary {
    pub workspace_dir: PathBuf,
    pub state: FlowRunState,
}

/// Structured deterministic instruction emitted by `preen flow status` / `preen flow next`
/// so any host Coordinator LLM, Direct CLI runner, or External Bridge (Orca) gets an exact contract.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FlowStepDispatch {
    pub workflow_id: String,
    pub slug: String,
    pub status: FlowRunStatus,
    pub stage_index: usize,
    pub total_stages: usize,
    pub stage_id: String,
    pub stage_title: String,
    pub stage_kind: WorkflowStageKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_route: Option<ResolvedRoute>,
    pub backend: WorkflowBackendKind,
    pub rendered_instruction: String,
    pub required_inputs: Vec<String>,
    pub expected_outputs: Vec<String>,
    pub worktree_isolation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headless_cli_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_command_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
}

const HEADLESS_STAGE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const GATE_CHECK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

fn validate_workflow_artifact_template(
    workflow_id: &str,
    stage_id: &str,
    field_name: &str,
    raw_tpl: &str,
) -> Result<()> {
    let trimmed = raw_tpl.trim();
    if trimmed.is_empty() {
        bail!("工作流 `{workflow_id}` 阶段 `{stage_id}` 的 `{field_name}` 包含空路径");
    }
    if trimmed.contains("{{task}}") {
        bail!(
            "工作流 `{workflow_id}` 阶段 `{stage_id}` 的 `{field_name}` 禁止使用未校验自由文本 `{{{{task}}}}`（仅支持 `{{{{slug}}}}`）：{trimmed}"
        );
    }
    let probe = render_safe_slug_vars(trimmed, "safe-slug");
    ensure_safe_workspace_rel_path(&probe)
        .map(|_| ())
        .with_context(|| format!("工作流 `{workflow_id}` 阶段 `{stage_id}` 的 `{field_name}` 非法"))
}

fn ensure_safe_workspace_rel_path(rel: &str) -> Result<PathBuf> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        bail!("产物路径不能为空或包含控制字符：`{rel}`");
    }
    let path = Path::new(trimmed);
    if path.is_absolute()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("拒绝越界或绝对产物路径（必须为工作区内的相对路径且不含 `..`）：`{rel}`");
    }
    Ok(path.to_path_buf())
}

fn flow_run_state_path(workspace_dir: &Path, slug: &str) -> PathBuf {
    workspace_dir
        .join(".preen")
        .join("flow")
        .join(slug)
        .join("state.json")
}

fn flow_run_lock_path(workspace_dir: &Path, slug: &str) -> PathBuf {
    workspace_dir
        .join(".preen")
        .join("flow")
        .join(slug)
        .join(".state.lock")
}

fn render_safe_slug_vars(raw: &str, slug: &str) -> String {
    raw.replace("{{slug}}", slug)
        .replace("{{feature_slug}}", slug)
}

fn render_instruction_vars(raw: &str, slug: &str, task: &str) -> String {
    render_safe_slug_vars(raw, slug).replace("{{task}}", task)
}

fn quote_shell_arg(arg: &str) -> String {
    if cfg!(target_os = "windows") {
        let escaped = arg.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else if !arg.is_empty()
        && arg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b':'))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\"'\"'"))
    }
}

#[allow(clippy::too_many_arguments)]
fn render_custom_bridge_command(
    tpl: &str,
    agent: &str,
    model: &str,
    prompt_file: &str,
    cwd: &str,
    worktree: &str,
    slug: &str,
    stage: &str,
) -> String {
    tpl.replace("{agent}", &quote_shell_arg(agent))
        .replace("{model}", &quote_shell_arg(model))
        .replace("{prompt_file}", &quote_shell_arg(prompt_file))
        .replace("{cwd}", &quote_shell_arg(cwd))
        .replace("{worktree}", &quote_shell_arg(worktree))
        .replace("{slug}", &quote_shell_arg(slug))
        .replace("{stage}", &quote_shell_arg(stage))
}

fn ensure_git_info_exclude_preen(workspace_dir: &Path) {
    let mut cur = Some(workspace_dir);
    let mut git_entry = None;
    while let Some(p) = cur {
        let candidate = p.join(".git");
        if candidate.exists() {
            git_entry = Some(candidate);
            break;
        }
        cur = p.parent();
    }
    let Some(dot_git) = git_entry else {
        return;
    };
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if let Ok(raw) = fs::read_to_string(&dot_git)
        && let Some(rel) = raw.trim().strip_prefix("gitdir:")
    {
        let target = PathBuf::from(rel.trim());
        if target.is_absolute() {
            target
        } else {
            dot_git.parent().map(|p| p.join(target)).unwrap_or(dot_git)
        }
    } else {
        return;
    };
    // Only touch `info/exclude` inside an initialized Git repository (`HEAD` exists)
    if !git_dir.join("HEAD").is_file() {
        return;
    }
    let info_dir = git_dir.join("info");
    let exclude_path = info_dir.join("exclude");
    let existing = fs::read_to_string(&exclude_path).unwrap_or_default();
    if existing
        .lines()
        .any(|l| matches!(l.trim(), ".preen" | ".preen/" | "/.preen" | "/.preen/"))
    {
        return;
    }
    if fs::create_dir_all(&info_dir).is_ok() {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(".preen/\n");
        let _ = atomic_write_str(&exclude_path, &updated);
    }
}

pub(crate) fn record_active_flow_pointer_best_effort(
    paths_opt: Option<&PreenPaths>,
    workspace_dir: &Path,
    slug: &str,
    completed: bool,
) {
    let resolved;
    let paths = match paths_opt {
        Some(p) => p,
        None => match PreenPaths::resolve() {
            Ok(p) => {
                resolved = p;
                &resolved
            }
            Err(_) => return,
        },
    };
    let idx_path = paths.data_dir.join("active_flows.json");
    let ws_canon = fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
    let key = format!("{}::{slug}", ws_canon.to_string_lossy());
    let mut map: BTreeMap<String, (PathBuf, String)> = fs::read_to_string(&idx_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if completed {
        map.remove(&key);
    } else {
        map.insert(key, (ws_canon, slug.to_string()));
    }
    map.retain(|_, (ws, s)| flow_run_state_path(ws, s).is_file());
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = atomic_write_str(&idx_path, &json);
    }
}

/// Lists active (non-completed) workflow runs discovered from `active_flows.json`, the current
/// working directory, and any configured `ProjectWorkspace` skill sources for GUI inspection/approval.
pub fn list_active_flow_runs(
    paths: &PreenPaths,
    extra_workspaces: &[PathBuf],
) -> Vec<ActiveFlowRunSummary> {
    let mut candidates: BTreeSet<(PathBuf, String)> = BTreeSet::new();
    let idx_path = paths.data_dir.join("active_flows.json");
    if let Ok(raw) = fs::read_to_string(&idx_path)
        && let Ok(map) = serde_json::from_str::<BTreeMap<String, (PathBuf, String)>>(&raw)
    {
        for (_, pair) in map {
            candidates.insert(pair);
        }
    }
    let mut scan_roots: Vec<PathBuf> = extra_workspaces.to_vec();
    if let Ok(cwd) = std::env::current_dir() {
        scan_roots.push(cwd);
    }
    for root in scan_roots {
        let flow_root = root.join(".preen").join("flow");
        if let Ok(rd) = fs::read_dir(&flow_root) {
            for entry in rd.flatten() {
                if let Some(slug) = entry.file_name().to_str()
                    && validate_safe_slug(slug).is_ok()
                    && entry.path().join("state.json").is_file()
                {
                    let canon = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
                    candidates.insert((canon, slug.to_string()));
                }
            }
        }
    }

    let mut out = Vec::new();
    for (ws, slug) in candidates {
        if let Ok(state) = load_flow_run_state(&ws, &slug)
            && state.status != FlowRunStatus::Completed
        {
            out.push(ActiveFlowRunSummary {
                workspace_dir: ws,
                state,
            });
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.state.updated_at));
    out
}

fn resolve_state_stage_index(def: &WorkflowDefinition, state: &FlowRunState) -> usize {
    if let Some(ref sid) = state.current_stage_id
        && let Some(pos) = def.stages.iter().position(|s| &s.id == sid)
    {
        return pos;
    }
    state.current_stage_index
}

fn compute_file_sha256_hex(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(format!("{:x}", hasher.finalize()))
}

fn matches_single_transition_clause(line: &str, clause: &str) -> bool {
    let mut pat = clause.trim();
    if pat.is_empty() {
        return false;
    }
    let anchored_start = pat.starts_with('^');
    let anchored_end = pat.ends_with('$');
    if anchored_start {
        pat = &pat[1..];
    }
    if anchored_end && !pat.is_empty() {
        pat = &pat[..pat.len() - 1];
    }
    // Normalize common regex whitespace escapes (`\s*`, `\s+`, `[[:space:]]*`) for clean matching
    let norm_pat: String = pat
        .replace("[[:space:]]*", " ")
        .replace("[[:space:]]+", " ")
        .replace("\\s*", " ")
        .replace("\\s+", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let norm_line: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if anchored_start && anchored_end {
        norm_line == norm_pat
    } else if anchored_start {
        norm_line.starts_with(&norm_pat)
    } else if anchored_end {
        norm_line.ends_with(&norm_pat)
    } else {
        norm_line == norm_pat || line.contains(pat)
    }
}

pub fn matches_transition_pattern(content: &str, pattern: &str) -> bool {
    let clauses: Vec<&str> = pattern
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if clauses.is_empty() {
        return false;
    }
    content.lines().any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty()
            && clauses
                .iter()
                .any(|c| matches_single_transition_clause(trimmed, c))
    })
}

/// Initializes a new deterministic workflow run at `<workspace_dir>/.preen/flow/<slug>/state.json`.
#[allow(clippy::too_many_arguments)]
pub fn start_workflow_run(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    slug: &str,
    task: &str,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    validate_safe_slug(slug)?;
    def.validate()?;
    ensure_git_info_exclude_preen(workspace_dir);
    let _guard = acquire_exclusive_file_lock(&flow_run_lock_path(workspace_dir, slug))?;

    // Purge any stale `.preen/flow/<slug>/` stage artifacts from a previous run of the same slug
    // so a restarted slug cannot bypass gates using leftover files!
    let run_dir = workspace_dir.join(".preen").join("flow").join(slug);
    if let Ok(rd) = fs::read_dir(&run_dir) {
        for entry in rd.flatten() {
            let fname = entry.file_name();
            let name = fname.to_string_lossy();
            if name == ".state.lock" || name == "state.json" {
                continue;
            }
            let _ = remove_entry_no_follow(&entry.path());
        }
    }

    let now = Utc::now();
    let first_stage_id = def.stages.first().map(|s| s.id.clone());
    let state = FlowRunState {
        workflow_id: def.id.clone(),
        slug: slug.to_string(),
        task: task.trim().to_string(),
        current_stage_index: 0,
        current_stage_id: first_stage_id,
        status: FlowRunStatus::Running,
        approved_stages: BTreeSet::new(),
        retry_counts: BTreeMap::new(),
        locked_artifact_hashes: BTreeMap::new(),
        started_at: now,
        updated_at: now,
        last_gate_error: None,
    };
    save_flow_run_state_unlocked(workspace_dir, &state)?;
    record_active_flow_pointer_best_effort(None, workspace_dir, slug, false);
    build_stage_dispatch(
        workspace_dir,
        def,
        &state,
        providers,
        models,
        routing,
        quota,
        inventory,
    )
}

pub fn load_flow_run_state(workspace_dir: &Path, slug: &str) -> Result<FlowRunState> {
    validate_safe_slug(slug)?;
    let p = flow_run_state_path(workspace_dir, slug);
    let raw = fs::read_to_string(&p)
        .with_context(|| format!("未找到工作流运行实例 `{slug}`（{}）", p.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("解析运行状态失败：{}", p.display()))
}

fn save_flow_run_state_unlocked(workspace_dir: &Path, state: &FlowRunState) -> Result<()> {
    validate_safe_slug(&state.slug)?;
    let p = flow_run_state_path(workspace_dir, &state.slug);
    let mut json = serde_json::to_string_pretty(state)?;
    json.push('\n');
    atomic_write_str(&p, &json)
}

pub fn save_flow_run_state(workspace_dir: &Path, state: &FlowRunState) -> Result<()> {
    validate_safe_slug(&state.slug)?;
    let _guard = acquire_exclusive_file_lock(&flow_run_lock_path(workspace_dir, &state.slug))?;
    save_flow_run_state_unlocked(workspace_dir, state)
}

/// Records explicit human approval for the current stage so an approval gate unlocks.
pub fn approve_current_stage(workspace_dir: &Path, slug: &str) -> Result<FlowRunState> {
    validate_safe_slug(slug)?;
    let _guard = acquire_exclusive_file_lock(&flow_run_lock_path(workspace_dir, slug))?;
    let mut state = load_flow_run_state(workspace_dir, slug)?;
    state
        .approved_stages
        .insert(format!("idx:{}", state.current_stage_index));
    if let Some(ref sid) = state.current_stage_id {
        state.approved_stages.insert(format!("id:{sid}"));
    }
    if state.status == FlowRunStatus::AwaitingApproval {
        state.status = FlowRunStatus::Running;
    }
    state.last_gate_error = None;
    state.updated_at = Utc::now();
    save_flow_run_state_unlocked(workspace_dir, &state)?;
    Ok(state)
}

/// Validated human approval used by `preen flow approve` and Preen Desktop GUI: rejects pre-approval
/// before required stage outputs exist and rejects stages without `require_approval = true`.
pub fn approve_current_stage_checked(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    slug: &str,
) -> Result<FlowRunState> {
    validate_safe_slug(slug)?;
    def.validate()?;
    let _guard = acquire_exclusive_file_lock(&flow_run_lock_path(workspace_dir, slug))?;
    let mut state = load_flow_run_state(workspace_dir, slug)?;
    let idx = resolve_state_stage_index(def, &state);
    let cur_stage = def
        .stages
        .get(idx)
        .with_context(|| format!("工作流 `{}` 当前阶段索引越界", def.id))?;
    if !cur_stage.require_approval {
        bail!(
            "当前阶段 `{}` ({}) 未设置人工审批门禁（无需运行 `approve`）",
            cur_stage.id,
            cur_stage.title
        );
    }
    let effective_root = active_managed_worktree_dir(workspace_dir, slug)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| workspace_dir.to_path_buf());
    let ws_canon = fs::canonicalize(&effective_root).unwrap_or(effective_root.clone());
    for raw_out in &cur_stage.outputs {
        let rel = render_safe_slug_vars(raw_out, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let full = effective_root.join(&rel_path);
        let within = fs::canonicalize(&full)
            .map(|c| c.starts_with(&ws_canon))
            .unwrap_or(false);
        let ok = within && fs::metadata(&full).is_ok_and(|m| m.is_file() && m.len() > 0);
        if !ok {
            bail!(
                "无法提前批准阶段 `{}`：必需产物文件尚未生成或为空 `{rel}`",
                cur_stage.id
            );
        }
    }
    state.current_stage_index = idx;
    state.current_stage_id = Some(cur_stage.id.clone());
    state.approved_stages.insert(format!("idx:{idx}"));
    state.approved_stages.insert(format!("id:{}", cur_stage.id));
    if state.status == FlowRunStatus::AwaitingApproval {
        state.status = FlowRunStatus::Running;
    }
    state.last_gate_error = None;
    state.updated_at = Utc::now();
    save_flow_run_state_unlocked(workspace_dir, &state)?;
    Ok(state)
}

fn active_managed_worktree_dir(workspace_dir: &Path, slug: &str) -> Option<PathBuf> {
    let p = workspace_dir.join(".preen").join("worktrees").join(slug);
    p.join(".git").exists().then_some(p)
}

/// Enforces current stage exit gates (required output files non-empty, human approval, and
/// deterministic `check_command` exit code with automatic retry rollback on failure) before
/// advancing `state.current_stage_index` to the next stage!
#[allow(clippy::too_many_arguments)]
pub fn advance_workflow_run(
    paths: &PreenPaths,
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    slug: &str,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    validate_safe_slug(slug)?;
    def.validate()?;
    let _guard = acquire_exclusive_file_lock(&flow_run_lock_path(workspace_dir, slug))?;
    let mut state = load_flow_run_state(workspace_dir, slug)?;
    if state.status == FlowRunStatus::Completed {
        return build_stage_dispatch(
            workspace_dir,
            def,
            &state,
            providers,
            models,
            routing,
            quota,
            inventory,
        );
    }

    let cur_idx = resolve_state_stage_index(def, &state);
    state.current_stage_index = cur_idx;
    let Some(cur_stage) = def.stages.get(cur_idx) else {
        state.status = FlowRunStatus::Completed;
        save_flow_run_state_unlocked(workspace_dir, &state)?;
        record_active_flow_pointer_best_effort(Some(paths), workspace_dir, slug, true);
        return build_stage_dispatch(
            workspace_dir,
            def,
            &state,
            providers,
            models,
            routing,
            quota,
            inventory,
        );
    };
    state.current_stage_id = Some(cur_stage.id.clone());

    let effective_root = active_managed_worktree_dir(workspace_dir, &state.slug)
        .unwrap_or_else(|| workspace_dir.to_path_buf());
    let ws_canon =
        fs::canonicalize(&effective_root).unwrap_or_else(|_| effective_root.to_path_buf());

    // Gate 0: Verify required `inputs` exist, are non-empty, and any locked upstream contract
    // artifacts (such as `01-design.md`, `02-plan.md`, `verify.sh`) have not been deleted or
    // tampered with by a coding sub-agent!
    let cur_rendered_outputs: BTreeSet<String> = cur_stage
        .outputs
        .iter()
        .map(|o| render_safe_slug_vars(o, &state.slug))
        .collect();
    for raw_in in &cur_stage.inputs {
        let rel = render_safe_slug_vars(raw_in, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let full = if effective_root.join(&rel_path).exists() {
            effective_root.join(&rel_path)
        } else {
            workspace_dir.join(&rel_path)
        };
        if !fs::metadata(&full).is_ok_and(|m| m.is_file() && m.len() > 0) {
            let msg = format!(
                "阶段 `{}` 前置输入缺失：必需上游文件不存在或为空 `{rel}`",
                cur_stage.id
            );
            state.status = FlowRunStatus::BlockedGate;
            state.last_gate_error = Some(msg.clone());
            state.updated_at = Utc::now();
            save_flow_run_state_unlocked(workspace_dir, &state)?;
            let mut disp = build_stage_dispatch(
                workspace_dir,
                def,
                &state,
                providers,
                models,
                routing,
                quota,
                inventory,
            )?;
            disp.blocker = Some(msg);
            return Ok(disp);
        }
    }
    for (locked_rel, locked_hash) in &state.locked_artifact_hashes {
        if cur_rendered_outputs.contains(locked_rel) {
            continue;
        }
        let Ok(rel_path) = ensure_safe_workspace_rel_path(locked_rel) else {
            continue;
        };
        let check_path = if effective_root.join(&rel_path).exists() {
            effective_root.join(&rel_path)
        } else {
            workspace_dir.join(&rel_path)
        };
        let actual_hash = compute_file_sha256_hex(&check_path);
        if actual_hash.as_deref() != Some(locked_hash.as_str()) {
            let msg = format!(
                "安全门禁拦截：检测到上游锁定契约产物 `{locked_rel}` 被删改（严禁在下游阶段删除或篡改设计规格/测试门禁脚本）"
            );
            state.status = FlowRunStatus::BlockedGate;
            state.last_gate_error = Some(msg.clone());
            state.updated_at = Utc::now();
            save_flow_run_state_unlocked(workspace_dir, &state)?;
            let mut disp = build_stage_dispatch(
                workspace_dir,
                def,
                &state,
                providers,
                models,
                routing,
                quota,
                inventory,
            )?;
            disp.blocker = Some(msg);
            return Ok(disp);
        }
    }

    // Gate 1: Verify all declared `outputs` exist strictly inside `effective_root` (or `workspace_dir`) and are non-empty
    let orig_ws_canon =
        fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
    for raw_out in &cur_stage.outputs {
        let rel = render_safe_slug_vars(raw_out, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let full = if effective_root.join(&rel_path).exists() {
            effective_root.join(&rel_path)
        } else {
            workspace_dir.join(&rel_path)
        };
        let within_workspace = fs::canonicalize(&full)
            .map(|c| c.starts_with(&ws_canon) || c.starts_with(&orig_ws_canon))
            .unwrap_or(false);
        let ok = within_workspace && fs::metadata(&full).is_ok_and(|m| m.is_file() && m.len() > 0);
        if !ok {
            let msg = format!(
                "阶段 `{}` 门禁拦截：必需产物文件不存在或为空 `{rel}`",
                cur_stage.id
            );
            state.status = FlowRunStatus::BlockedGate;
            state.last_gate_error = Some(msg.clone());
            state.updated_at = Utc::now();
            save_flow_run_state_unlocked(workspace_dir, &state)?;
            let mut disp = build_stage_dispatch(
                workspace_dir,
                def,
                &state,
                providers,
                models,
                routing,
                quota,
                inventory,
            )?;
            disp.blocker = Some(msg);
            return Ok(disp);
        }
    }

    // Gate 2: Deterministic shell / test command gate (`Verify` stage or stage `check_command`)
    if let Some(ref check_cmd) = cur_stage.check_command {
        if check_cmd.contains("{{task}}") {
            bail!(
                "阶段 `{}` 的 `check_command` 禁止直接拼接 `{{{{task}}}}`（请使用环境变量 `$PREEN_FLOW_TASK`）",
                cur_stage.id
            );
        }
        let rendered_cmd = render_safe_slug_vars(check_cmd, &state.slug);
        let (passed, combined_out) = run_gate_shell_command(
            paths,
            &effective_root,
            &rendered_cmd,
            &state.slug,
            &state.task,
        )?;
        if !passed {
            let retries = state
                .retry_counts
                .entry(cur_stage.id.clone())
                .and_modify(|c| *c = c.saturating_add(1))
                .or_insert(1);
            let cur_try = *retries;

            if let Some(ref rollback_id) = cur_stage.on_fail_goto
                && cur_try <= cur_stage.max_retries
                && let Some(target_idx) = def.stages.iter().position(|s| &s.id == rollback_id)
            {
                // Archive & clear stale outputs and approvals across `[target_idx..=cur_idx]` so
                // round N+1 can never falsely coast past Gate 1/2/3 on round N's stale artifacts,
                // while preserving `<output>.attempt-<cur_try>` for the coding agent to read!
                let lo = target_idx.min(cur_idx);
                let hi = target_idx.max(cur_idx);
                for k in lo..=hi {
                    if let Some(st) = def.stages.get(k) {
                        state.approved_stages.remove(&format!("idx:{k}"));
                        state.approved_stages.remove(&format!("id:{}", st.id));
                        for raw_out in &st.outputs {
                            let rel = render_safe_slug_vars(raw_out, &state.slug);
                            state.locked_artifact_hashes.remove(&rel);
                            if let Ok(rel_path) = ensure_safe_workspace_rel_path(&rel) {
                                for root in [&effective_root, workspace_dir] {
                                    let full = root.join(&rel_path);
                                    if full.is_file() {
                                        let archive = PathBuf::from(format!(
                                            "{}.attempt-{cur_try}",
                                            full.display()
                                        ));
                                        let _ = fs::rename(&full, &archive);
                                    }
                                }
                            }
                        }
                    }
                }

                let msg = format!(
                    "测试门禁 `{rendered_cmd}` 未通过（第 {cur_try}/{} 次），旧产物已归档为 `.attempt-{cur_try}`，已自动打回阶段 `{rollback_id}` 修复：{}",
                    cur_stage.max_retries,
                    truncate_tail(&combined_out, 320)
                );
                state.current_stage_index = target_idx;
                state.current_stage_id = Some(def.stages[target_idx].id.clone());
                state.status = FlowRunStatus::Running;
                state.last_gate_error = Some(msg.clone());
                state.updated_at = Utc::now();
                save_flow_run_state_unlocked(workspace_dir, &state)?;
                record_active_flow_pointer_best_effort(Some(paths), workspace_dir, slug, false);
                let mut disp = build_stage_dispatch(
                    workspace_dir,
                    def,
                    &state,
                    providers,
                    models,
                    routing,
                    quota,
                    inventory,
                )?;
                disp.blocker = Some(msg);
                return Ok(disp);
            }

            let msg = format!(
                "阶段 `{}` 验证命令 `{rendered_cmd}` 失败（已达最大重试次数 {}）：{}",
                cur_stage.id,
                cur_stage.max_retries,
                truncate_tail(&combined_out, 320)
            );
            state.status = FlowRunStatus::BlockedGate;
            state.last_gate_error = Some(msg.clone());
            state.updated_at = Utc::now();
            save_flow_run_state_unlocked(workspace_dir, &state)?;
            let mut disp = build_stage_dispatch(
                workspace_dir,
                def,
                &state,
                providers,
                models,
                routing,
                quota,
                inventory,
            )?;
            disp.blocker = Some(msg);
            return Ok(disp);
        }
    }

    // Gate 3: Human Approval Lock (`require_approval = true`)
    let approval_key_idx = format!("idx:{cur_idx}");
    let approval_key_id = format!("id:{}", cur_stage.id);
    let is_approved = state.approved_stages.contains(&approval_key_idx)
        || state.approved_stages.contains(&approval_key_id);
    if cur_stage.require_approval && !is_approved {
        let msg = format!(
            "阶段 `{}` ({}) 产物已就绪，等待人工确认（严禁 AI 自行调用审批命令；请提示用户在独立终端运行 `preen flow approve {}` 或在 Preen 桌面端点击批准）",
            cur_stage.id, cur_stage.title, state.slug
        );
        state.status = FlowRunStatus::AwaitingApproval;
        state.last_gate_error = Some(msg.clone());
        state.updated_at = Utc::now();
        save_flow_run_state_unlocked(workspace_dir, &state)?;
        record_active_flow_pointer_best_effort(Some(paths), workspace_dir, slug, false);
        let mut disp = build_stage_dispatch(
            workspace_dir,
            def,
            &state,
            providers,
            models,
            routing,
            quota,
            inventory,
        )?;
        disp.blocker = Some(msg);
        return Ok(disp);
    }

    // Lock SHA-256 hashes of all outputs finalized by this stage so downstream stages cannot
    // tamper with or delete approved specs, plans, or verification scripts!
    for raw_out in &cur_stage.outputs {
        let rel = render_safe_slug_vars(raw_out, &state.slug);
        if let Ok(rel_path) = ensure_safe_workspace_rel_path(&rel) {
            let full = if effective_root.join(&rel_path).is_file() {
                effective_root.join(&rel_path)
            } else {
                workspace_dir.join(&rel_path)
            };
            if let Some(hash) = compute_file_sha256_hex(&full) {
                state.locked_artifact_hashes.insert(rel, hash);
            }
        }
    }

    // Determine next stage via conditional `transitions`, optional `next_stage`, or linear `cur_idx + 1`!
    let mut matched_target_idx: Option<usize> = None;
    for tr in &cur_stage.transitions {
        let rel = render_safe_slug_vars(&tr.match_file, &state.slug);
        if let Ok(rel_path) = ensure_safe_workspace_rel_path(&rel) {
            let full = if effective_root.join(&rel_path).is_file() {
                effective_root.join(&rel_path)
            } else {
                workspace_dir.join(&rel_path)
            };
            if let Ok(content) = fs::read_to_string(&full)
                && matches_transition_pattern(&content, &tr.match_pattern)
                && let Some(pos) = def.stages.iter().position(|s| s.id == tr.goto)
            {
                matched_target_idx = Some(pos);
                break;
            }
        }
    }
    if matched_target_idx.is_none()
        && let Some(ref next_id) = cur_stage.next_stage
    {
        matched_target_idx = def.stages.iter().position(|s| &s.id == next_id);
    }

    if let Some(next_idx) = matched_target_idx {
        state.current_stage_index = next_idx;
        state.current_stage_id = Some(def.stages[next_idx].id.clone());
        state.status = FlowRunStatus::Running;
    } else if cur_idx + 1 >= def.stages.len() {
        state.status = FlowRunStatus::Completed;
    } else {
        let next_idx = cur_idx + 1;
        state.current_stage_index = next_idx;
        state.current_stage_id = Some(def.stages[next_idx].id.clone());
        state.status = FlowRunStatus::Running;
    }
    state.last_gate_error = None;
    state.updated_at = Utc::now();
    save_flow_run_state_unlocked(workspace_dir, &state)?;
    record_active_flow_pointer_best_effort(
        Some(paths),
        workspace_dir,
        slug,
        state.status == FlowRunStatus::Completed,
    );

    build_stage_dispatch(
        workspace_dir,
        def,
        &state,
        providers,
        models,
        routing,
        quota,
        inventory,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_stage_dispatch(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    state: &FlowRunState,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    let total_stages = def.stages.len();
    let idx = resolve_state_stage_index(def, state).min(total_stages.saturating_sub(1));
    let stage = &def.stages[idx];

    let rendered_instruction =
        render_instruction_vars(&stage.instruction, &state.slug, &state.task);
    let required_inputs: Vec<String> = stage
        .inputs
        .iter()
        .map(|s| render_safe_slug_vars(s, &state.slug))
        .collect();
    let expected_outputs: Vec<String> = stage
        .outputs
        .iter()
        .map(|s| render_safe_slug_vars(s, &state.slug))
        .collect();

    let mut route_resolution_err: Option<String> = None;
    let resolved_route = if state.status == FlowRunStatus::Completed {
        None
    } else if let Some(pinned) = stage.pinned_agent {
        Some(ResolvedRoute {
            role: stage.role.clone().unwrap_or_else(|| "pinned".into()),
            agent: pinned,
            binary_path: inventory
                .get(pinned)
                .and_then(|i| i.primary_binary())
                .map(|b| b.path.clone()),
            provider: None,
            model: stage.pinned_model.clone(),
            effective_score: 999,
            fallback_used: false,
            backend: routing.backend,
            reason: "阶段显式固定 Agent".into(),
            skipped_candidates: Vec::new(),
        })
    } else if let Some(ref role_name) = stage.role {
        match resolve_role_route(
            role_name,
            providers,
            models,
            routing,
            quota,
            inventory,
            Utc::now(),
        ) {
            Ok(r) => Some(r),
            Err(e) => {
                route_resolution_err = Some(e.to_string());
                None
            }
        }
    } else {
        None
    };

    let headless_cli_preview = resolved_route.as_ref().map(|r| {
        format_headless_cli_command(
            r.agent,
            r.model.as_deref(),
            &rendered_instruction,
            workspace_dir,
            stage.worktree_isolation,
        )
    });

    let bridge_command_preview = if routing.backend == WorkflowBackendKind::CustomBridge {
        resolved_route.as_ref().and_then(|r| {
            let prompt_preview = workspace_dir
                .join(".preen")
                .join("flow")
                .join(&state.slug)
                .join(format!("prompt-{}.md", stage.id));
            routing.bridge_command_template.as_deref().map(|tpl| {
                render_custom_bridge_command(
                    tpl,
                    r.agent.as_str(),
                    r.model.as_deref().unwrap_or("default"),
                    &prompt_preview.to_string_lossy(),
                    &workspace_dir.to_string_lossy(),
                    if stage.worktree_isolation {
                        "true"
                    } else {
                        "false"
                    },
                    &state.slug,
                    &stage.id,
                )
            })
        })
    } else {
        None
    };

    Ok(FlowStepDispatch {
        workflow_id: def.id.clone(),
        slug: state.slug.clone(),
        status: state.status,
        stage_index: idx,
        total_stages,
        stage_id: stage.id.clone(),
        stage_title: stage.title.clone(),
        stage_kind: stage.kind,
        resolved_route,
        backend: routing.backend,
        rendered_instruction,
        required_inputs,
        expected_outputs,
        worktree_isolation: stage.worktree_isolation,
        headless_cli_preview,
        bridge_command_preview,
        blocker: state.last_gate_error.clone().or(route_resolution_err),
    })
}

/// Detected CLI capability profile for an installed `codex` binary (`codex exec --help`),
/// supporting both modern `codex-cli >= 0.17x` and older legacy releases without breaking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodexExecCapabilities {
    /// Supports `-m` / `--model <MODEL>` directly on `codex exec` (modern preferred over deprecated `-c`).
    pub has_model_flag: bool,
    /// Supports legacy `-c` / `--config <key=value>` override.
    pub has_config_flag: bool,
    /// Supports `--approve-for-me` (automatic non-interactive approval inside `workspace-write` sandbox).
    pub has_approve_for_me: bool,
    /// Supports `-s` / `--sandbox <SANDBOX_MODE>` (`workspace-write`).
    pub has_sandbox_flag: bool,
    /// Supports legacy `--full-auto` flag (`-a on-failure -s workspace-write` on older `codex-cli`).
    pub has_full_auto: bool,
    /// Supports `--worktree` to run inside a managed Git worktree.
    pub has_worktree: bool,
    /// Supports `--trust` to persist project trust for non-interactive runs (without overriding explicit `untrusted`).
    pub has_trust: bool,
    /// Supports `--skip-git-repo-check` so non-Git directories do not abort headless execution.
    pub has_skip_git_repo_check: bool,
}

impl Default for CodexExecCapabilities {
    /// Modern `codex-cli` (`0.178+`) baseline used for UI/CLI previews or if help probing fails.
    fn default() -> Self {
        Self {
            has_model_flag: true,
            has_config_flag: true,
            has_approve_for_me: true,
            has_sandbox_flag: true,
            has_full_auto: false,
            has_worktree: true,
            has_trust: true,
            has_skip_git_repo_check: true,
        }
    }
}

impl CodexExecCapabilities {
    /// Parses `codex exec --help` output into a version-agnostic capability profile.
    pub fn from_help_text(help: &str) -> Self {
        let has_token = |needle: &str| help.contains(needle);
        let has_model_flag = has_token("--model") || has_token("-m,");
        let has_config_flag = has_token("--config") || has_token("-c,");
        // Guard against custom test shims whose `--help` prints dummy version text instead of flags
        if !has_model_flag
            && !has_config_flag
            && !has_token("--sandbox")
            && !has_token("--full-auto")
        {
            return Self::default();
        }
        Self {
            has_model_flag,
            has_config_flag,
            has_approve_for_me: has_token("--approve-for-me"),
            has_sandbox_flag: has_token("--sandbox") || has_token("-s,"),
            has_full_auto: has_token("--full-auto"),
            has_worktree: has_token("--worktree"),
            has_trust: has_token("--trust"),
            has_skip_git_repo_check: has_token("--skip-git-repo-check"),
        }
    }

    /// Probes `codex exec --help` on the target binary (fast ~15ms local call) and falls back
    /// gracefully to modern defaults if unavailable.
    pub fn probe(paths: &PreenPaths, bin: &Path) -> Self {
        let mut cmd = Command::new(bin);
        cmd.args(["exec", "--help"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_hidden_process(&mut cmd);
        if !paths.is_sandboxed() {
            cmd.env("PATH", build_augmented_path_env(paths, None));
        }
        match cmd.output() {
            Ok(out) if out.status.success() => {
                let text = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                Self::from_help_text(&text)
            }
            _ => Self::default(),
        }
    }

    /// Builds the exact non-interactive `codex exec` argument vector compatible with the detected
    /// `codex-cli` version (`-m` vs legacy `-c`, `--approve-for-me` vs `--full-auto` / `-s workspace-write`,
    /// `--worktree` when inside a Git repository, `--trust`, and `--skip-git-repo-check` outside Git).
    pub fn build_exec_args(
        self,
        model: Option<&str>,
        worktree_isolation: bool,
        in_git_repo: bool,
        prompt: &str,
    ) -> Vec<String> {
        let mut args = vec!["exec".to_string()];

        // 1. Model selection: prefer dedicated `-m <MODEL>` (since `-c` is deprecated in modern Codex),
        //    falling back to `-c model="..."` only on legacy binaries lacking `--model`.
        if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
            if self.has_model_flag {
                args.push("-m".to_string());
                args.push(m.to_string());
            } else if self.has_config_flag {
                args.push("-c".to_string());
                args.push(format!("model=\"{m}\""));
            }
        }

        // 2. Headless approval & workspace-write sandbox: `codex exec` cannot answer interactive prompts!
        if self.has_approve_for_me {
            args.push("--approve-for-me".to_string());
        } else if self.has_full_auto {
            args.push("--full-auto".to_string());
        } else if self.has_sandbox_flag {
            args.push("-s".to_string());
            args.push("workspace-write".to_string());
        }

        // 3. Project trust & Git worktree isolation / non-Git directory safety
        if self.has_trust {
            args.push("--trust".to_string());
        }
        if worktree_isolation && in_git_repo && self.has_worktree {
            args.push("--worktree".to_string());
        } else if !in_git_repo && self.has_skip_git_repo_check {
            args.push("--skip-git-repo-check".to_string());
        }

        args.push(prompt.to_string());
        args
    }
}

fn is_inside_git_worktree(dir: &Path) -> bool {
    let mut cur = Some(dir);
    while let Some(p) = cur {
        if p.join(".git").exists() {
            return true;
        }
        cur = p.parent();
    }
    false
}

fn is_real_git_repo_with_head(dir: &Path) -> bool {
    if !is_inside_git_worktree(dir) {
        return false;
    }
    let mut cmd = Command::new("git");
    configure_hidden_process(&mut cmd);
    cmd.arg("-C")
        .arg(dir)
        .args(["rev-parse", "--verify", "HEAD"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|st| st.success())
}

fn ensure_managed_flow_worktree(workspace_dir: &Path, slug: &str) -> Result<PathBuf> {
    validate_safe_slug(slug)?;
    let wt_dir = workspace_dir.join(".preen").join("worktrees").join(slug);
    if !wt_dir.join(".git").exists() {
        if let Some(parent) = wt_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        let branch = format!("preen/flow-{slug}");
        let mut cmd = Command::new("git");
        configure_hidden_process(&mut cmd);
        cmd.arg("-C")
            .arg(workspace_dir)
            .args(["worktree", "add", "-B", &branch])
            .arg(&wt_dir)
            .arg("HEAD")
            .stdin(Stdio::null());
        let out = cmd.output().context("创建受管 Git worktree 失败")?;
        if !out.status.success() {
            bail!(
                "创建受管 Git worktree 失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    let src_flow_dir = workspace_dir.join(".preen").join("flow").join(slug);
    let dst_flow_dir = wt_dir.join(".preen").join("flow").join(slug);
    if src_flow_dir.is_dir() {
        fs::create_dir_all(&dst_flow_dir)?;
        if let Ok(rd) = fs::read_dir(&src_flow_dir) {
            for entry in rd.flatten() {
                let fname = entry.file_name();
                if fname == ".state.lock" {
                    continue;
                }
                if entry.path().is_file() {
                    let _ = fs::copy(entry.path(), dst_flow_dir.join(fname));
                }
            }
        }
    }
    Ok(wt_dir)
}

fn sync_flow_artifacts_from_worktree(workspace_dir: &Path, wt_dir: &Path, slug: &str) {
    let wt_flow = wt_dir.join(".preen").join("flow").join(slug);
    let ws_flow = workspace_dir.join(".preen").join("flow").join(slug);
    if !wt_flow.is_dir() {
        return;
    }
    let _ = fs::create_dir_all(&ws_flow);
    if let Ok(rd) = fs::read_dir(&wt_flow) {
        for entry in rd.flatten() {
            let fname = entry.file_name();
            if fname == ".state.lock" || fname == "state.json" {
                continue;
            }
            if entry.path().is_file() {
                let _ = fs::copy(entry.path(), ws_flow.join(fname));
            }
        }
    }
}

fn is_genuine_rate_limit_error(stderr: &str, stdout: &str) -> bool {
    let err_lower = stderr.to_ascii_lowercase();
    let out_lower = stdout.to_ascii_lowercase();
    for hay in [&err_lower, &out_lower] {
        if hay.contains("rate_limit")
            || hay.contains("rate limit")
            || hay.contains("ratelimit")
            || hay.contains("too many requests")
            || hay.contains("quota exceeded")
            || hay.contains("insufficient_quota")
            || hay.contains("resource_exhausted")
            || hay.contains("http 429")
            || hay.contains("status 429")
            || hay.contains("status: 429")
            || hay.contains("status=429")
            || hay.contains("error 429")
            || hay.contains("code 429")
            || hay.contains("code: 429")
        {
            return true;
        }
    }
    if let Some(pos) = err_lower.find("429") {
        let prev_char = err_lower[..pos].chars().next_back();
        let after = &err_lower[pos + 3..];
        let looks_like_line_or_count = prev_char == Some(':')
            || prev_char.is_some_and(|c| c.is_ascii_alphanumeric())
            || after.starts_with(':')
            || after.starts_with(" passed")
            || after.starts_with(" test")
            || after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if !looks_like_line_or_count {
            return true;
        }
    }
    false
}

/// Formats the exact verified headless CLI invocation for supported local CLI coding agents
/// (`omp -p`, `codex exec`, `agy -p`, `claude -p`, `gemini -p`, `opencode run`).
pub fn format_headless_cli_command(
    agent: ManagedAgentId,
    model: Option<&str>,
    prompt: &str,
    cwd: &Path,
    worktree_isolation: bool,
) -> String {
    let short_prompt = ellipsize_for_preview(prompt, 72);
    match agent {
        ManagedAgentId::Omp => match model {
            Some(m) => format!("omp -p --model={m} --cwd {:?} {:?}", cwd, short_prompt),
            None => format!("omp -p --cwd {:?} {:?}", cwd, short_prompt),
        },
        ManagedAgentId::Pi => match model {
            Some(m) => format!("pi -p --model {m} {:?}", short_prompt),
            None => format!("pi -p {:?}", short_prompt),
        },
        ManagedAgentId::Codex => {
            let mut parts = vec!["codex".to_string(), "exec".to_string()];
            if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(format!("-m {m}"));
            }
            parts.push("--approve-for-me".to_string());
            parts.push("--trust".to_string());
            if worktree_isolation {
                parts.push("--worktree".to_string());
            }
            parts.push(format!("{short_prompt:?}"));
            parts.join(" ")
        }
        ManagedAgentId::Antigravity => match model {
            Some(m) => format!("agy -p --model {m} {:?}", short_prompt),
            None => format!("agy -p {:?}", short_prompt),
        },
        ManagedAgentId::ClaudeCode => match model {
            Some(m) => format!(
                "claude -p --permission-mode acceptEdits --model {m} {:?}",
                short_prompt
            ),
            None => format!("claude -p --permission-mode acceptEdits {:?}", short_prompt),
        },
        ManagedAgentId::GeminiCli => match model {
            Some(m) => format!(
                "gemini -p --approval-mode auto_edit -m {m} {:?}",
                short_prompt
            ),
            None => format!("gemini -p --approval-mode auto_edit {:?}", short_prompt),
        },
        ManagedAgentId::OpenCode => match model {
            Some(m) => format!("opencode run -m {m} {:?}", short_prompt),
            None => format!("opencode run {:?}", short_prompt),
        },
        other => format!("{} {:?}", other.cli_binary_names()[0], short_prompt),
    }
}

/// Executes the current delegated `Task` stage directly using Preen's built-in `DirectCli` driver
/// or user-configured `CustomBridge` command template, automatically capturing 429 rate-limit errors.
pub fn execute_current_stage_headless(
    paths: &PreenPaths,
    workspace_dir: &Path,
    dispatch: &FlowStepDispatch,
    bridge_template: Option<&str>,
) -> Result<String> {
    if dispatch.status == FlowRunStatus::Completed {
        return Ok("工作流已全部完成".into());
    }
    if matches!(dispatch.stage_kind, WorkflowStageKind::Interactive) {
        bail!(
            "当前阶段 `{}` 为交互式需求探讨阶段，请在主会话中与用户确认并写入产物后再执行 `preen flow next`",
            dispatch.stage_id
        );
    }

    let Some(ref route) = dispatch.resolved_route else {
        bail!(
            "当前阶段 `{}` 未绑定可自动调用的后台 Agent",
            dispatch.stage_id
        );
    };

    // Enforce required `inputs` existence before launching a headless CLI subprocess!
    for req_in in &dispatch.required_inputs {
        let rel_path = ensure_safe_workspace_rel_path(req_in)?;
        let candidate = active_managed_worktree_dir(workspace_dir, &dispatch.slug)
            .map(|wt| wt.join(&rel_path))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| workspace_dir.join(&rel_path));
        if !fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() > 0) {
            bail!(
                "无法执行阶段 `{}`：前置必需输入文件不存在或为空 `{req_in}`",
                dispatch.stage_id
            );
        }
    }

    let managed_wt = if dispatch.worktree_isolation && is_real_git_repo_with_head(workspace_dir) {
        Some(ensure_managed_flow_worktree(workspace_dir, &dispatch.slug)?)
    } else {
        active_managed_worktree_dir(workspace_dir, &dispatch.slug)
    };
    let exec_cwd: &Path = managed_wt.as_deref().unwrap_or(workspace_dir);

    let full_prompt = format!(
        "[Preen Workflow `{}` · Stage `{}` ({})]\nRequired Inputs: {}\nExpected Outputs: {}\n\nInstruction:\n{}",
        dispatch.workflow_id,
        dispatch.stage_id,
        dispatch.stage_title,
        if dispatch.required_inputs.is_empty() {
            "none".into()
        } else {
            dispatch.required_inputs.join(", ")
        },
        if dispatch.expected_outputs.is_empty() {
            "none".into()
        } else {
            dispatch.expected_outputs.join(", ")
        },
        dispatch.rendered_instruction
    );

    // Persist prompt file so external bridges (like Orca or custom scripts) can read it cleanly
    validate_safe_slug(&dispatch.slug)?;
    validate_safe_slug(&dispatch.stage_id)?;
    let run_dir = workspace_dir
        .join(".preen")
        .join("flow")
        .join(&dispatch.slug);
    fs::create_dir_all(&run_dir)?;
    let prompt_file = run_dir.join(format!("prompt-{}.md", dispatch.stage_id));
    atomic_write_str(&prompt_file, &full_prompt)?;

    let worktree_str = if dispatch.worktree_isolation {
        "true"
    } else {
        "false"
    };
    let model_str = route.model.as_deref().unwrap_or("");
    let prompt_file_str = prompt_file.to_string_lossy().into_owned();
    let cwd_str = exec_cwd.to_string_lossy().into_owned();

    let mut cmd = if dispatch.backend == WorkflowBackendKind::CustomBridge
        && let Some(tpl) = bridge_template
        && !tpl.trim().is_empty()
    {
        let rendered = render_custom_bridge_command(
            tpl,
            route.agent.as_str(),
            model_str,
            &prompt_file_str,
            &cwd_str,
            worktree_str,
            &dispatch.slug,
            &dispatch.stage_id,
        );
        let mut c = if cfg!(target_os = "windows") {
            let mut w = Command::new("cmd");
            w.arg("/C").arg(rendered);
            w
        } else {
            let mut u = Command::new("sh");
            u.arg("-c").arg(rendered);
            u
        };
        c.current_dir(exec_cwd)
            .env("PREEN_FLOW_AGENT", route.agent.as_str())
            .env("PREEN_FLOW_MODEL", model_str)
            .env("PREEN_FLOW_PROMPT_FILE", &prompt_file_str)
            .env("PREEN_FLOW_CWD", &cwd_str)
            .env("PREEN_FLOW_WORKTREE", worktree_str)
            .env("PREEN_FLOW_SLUG", &dispatch.slug)
            .env("PREEN_FLOW_STAGE", &dispatch.stage_id);
        c
    } else {
        let bin = route
            .binary_path
            .clone()
            .unwrap_or_else(|| PathBuf::from(route.agent.cli_binary_names()[0]));
        let is_win_batch = cfg!(target_os = "windows")
            && bin
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));
        let cli_prompt = if is_win_batch {
            // Windows `cmd.exe` rejects multiline batch arguments with `batch file arguments are invalid`;
            // flatten newlines to single-line spaces when targeting `.cmd`/`.bat` shims.
            full_prompt
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            full_prompt.clone()
        };
        let mut c = Command::new(&bin);
        c.current_dir(exec_cwd);
        match route.agent {
            ManagedAgentId::Omp => {
                c.arg("-p");
                if let Some(ref m) = route.model {
                    c.arg(format!("--model={m}"));
                }
                c.arg(&cli_prompt);
            }
            ManagedAgentId::Pi => {
                c.arg("-p");
                if let Some(ref m) = route.model {
                    c.arg("--model").arg(m);
                }
                c.arg(&cli_prompt);
            }
            ManagedAgentId::Codex => {
                let _ = crate::adapters::codex::CodexAdapter::ensure_project_trusted_if_configured(
                    paths, exec_cwd, 10,
                );
                let caps = CodexExecCapabilities::probe(paths, &bin);
                let in_git = is_inside_git_worktree(exec_cwd);
                // When Preen already placed `exec_cwd` inside `.preen/worktrees/<slug>`, avoid
                // asking Codex to spawn a second detached `~/.codex/worktrees` directory!
                let pass_codex_wt = dispatch.worktree_isolation && managed_wt.is_none();
                let exec_args = caps.build_exec_args(
                    route.model.as_deref(),
                    pass_codex_wt,
                    in_git,
                    &cli_prompt,
                );
                c.args(exec_args);
            }
            ManagedAgentId::Antigravity => {
                c.arg("-p");
                if let Some(ref m) = route.model {
                    c.arg("--model").arg(m);
                }
                c.arg(&cli_prompt);
            }
            ManagedAgentId::ClaudeCode => {
                c.args(["-p", "--permission-mode", "acceptEdits"]);
                if let Some(ref m) = route.model {
                    c.arg("--model").arg(m);
                }
                c.arg(&cli_prompt);
            }
            ManagedAgentId::GeminiCli => {
                c.args(["-p", "--approval-mode", "auto_edit"]);
                if let Some(ref m) = route.model {
                    c.arg("-m").arg(m);
                }
                c.arg(&cli_prompt);
            }
            ManagedAgentId::OpenCode => {
                c.arg("run");
                if let Some(ref m) = route.model {
                    c.arg("-m").arg(m);
                }
                c.arg(&cli_prompt);
            }
            _ => {
                c.arg(&cli_prompt);
            }
        }
        c
    };

    configure_hidden_process(&mut cmd);
    if !paths.is_sandboxed() {
        cmd.env("PATH", build_augmented_path_env(paths, None));
    }
    let output = run_command_with_timeout(
        cmd,
        HEADLESS_STAGE_TIMEOUT,
        &format!("阶段执行器 `{}`", route.agent.display_name()),
    )
    .with_context(|| format!("调起执行器 `{}` 失败", route.agent.display_name()))?;

    if let Some(ref wt) = managed_wt {
        sync_flow_artifacts_from_worktree(workspace_dir, wt, &dispatch.slug);
    }

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    if !output.status.success() {
        // Automatic 429 / Rate-Limit self-healing cooldown report (ignores `:429` line numbers / `429 passed`)!
        if is_genuine_rate_limit_error(&stderr, &stdout) {
            let _ = QuotaLedger::update_locked(paths, |q| {
                let dur = chrono::Duration::minutes(30);
                if let Some(ref mid) = route.model {
                    q.set_model_cooldown(
                        mid,
                        dur,
                        Some("Auto-detected 429 rate limit".into()),
                        Utc::now(),
                    )?;
                } else if let Some(ref pid) = route.provider {
                    q.set_provider_cooldown(
                        pid,
                        dur,
                        Some("Auto-detected 429 rate limit".into()),
                        Utc::now(),
                    )?;
                }
                Ok(())
            });
            bail!(
                "Agent `{}` 触发 429/配额限流，Preen 已自动将其标记冷却 30 分钟；请重新运行以自动切换热备模型！\n详情：{}",
                route.agent.display_name(),
                truncate_tail(&stderr, 280)
            );
        }
        bail!(
            "Agent `{}` 执行退出码非零 ({})：{}",
            route.agent.display_name(),
            output.status,
            truncate_tail(&stderr, 320)
        );
    }

    Ok(stdout)
}

fn run_gate_shell_command(
    paths: &PreenPaths,
    workspace_dir: &Path,
    command_str: &str,
    slug: &str,
    task: &str,
) -> Result<(bool, String)> {
    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command_str);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command_str);
        c
    };
    configure_hidden_process(&mut cmd);
    cmd.current_dir(workspace_dir)
        .stdin(Stdio::null())
        .env("PREEN_FLOW_SLUG", slug)
        .env("PREEN_FLOW_TASK", task);
    if !paths.is_sandboxed() {
        cmd.env("PATH", build_augmented_path_env(paths, None));
    }
    let out = run_command_with_timeout(
        cmd,
        GATE_CHECK_TIMEOUT,
        &format!("验证门禁命令 `{command_str}`"),
    )
    .with_context(|| format!("运行验证门禁命令失败：{command_str}"))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), combined))
}

fn ellipsize_for_preview(s: &str, max_chars: usize) -> String {
    let one_line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        one_line
    } else {
        let prefix: String = one_line.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

fn truncate_tail(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let total = trimmed.chars().count();
    if total <= max_chars {
        trimmed.to_string()
    } else {
        let tail: String = trimmed
            .chars()
            .skip(total.saturating_sub(max_chars))
            .collect();
        format!("…{tail}")
    }
}

// =============================================================================
// Cross-Agent Workflow Transpiler & Non-Destructive Mount Engine
// =============================================================================

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledWorkflowArtifact {
    pub target_path: PathBuf,
    pub format_label: &'static str,
    pub content: String,
}

/// Compiles a Preen `WorkflowDefinition` into the cleanest native format for `agent`:
/// - `HostNative` mode on Claude Code -> `~/.claude/workflows/<id>.js` (deterministic JS `agent()`/`pipeline()`)
/// - `HostNative` mode on Kiro -> `~/.kiro/workflows/<id>.workflow.yaml` (declarative YAML DAG)
/// - Gemini CLI -> `~/.gemini/commands/flow-<id>.toml` (native TOML `/flow-<id>` slash command)
/// - OpenCode -> `~/.config/opencode/commands/flow-<id>.md` (native `/flow-<id>` Markdown command)
/// - Oh My Pi (OMP) -> `~/.omp/agent/prompts/flow-<id>.md` (native `/flow-<id>` prompt template)
/// - Pi Coding Agent -> `~/.pi/agent/prompts/flow-<id>.md` (native `/flow-<id>` prompt template)
/// - Windsurf -> `~/.codeium/windsurf/global_workflows/flow-<id>.md` (Cascade global workflow, <=12k chars)
/// - Cline -> `~/.cline/workflows/flow-<id>.md`
/// - Roo Code -> `~/.roo/commands/flow-<id>.md`
/// - Trae -> `~/.trae/commands/flow-<id>.md`
/// - Cursor -> `~/.cursor/commands/flow-<id>.md`
/// - Claude Code / Codex / Antigravity / VS Code Copilot (default hybrid/bridge) -> manual-invoke
///   `SKILL.md` (`user-invocable: true`) in the agent's `skills/flow-<id>/SKILL.md`!
///
/// Pure zero-allocation format label lookup used by GUI render loops without compiling full scripts.
pub const fn workflow_target_format_label(
    agent: AgentId,
    backend: WorkflowBackendKind,
) -> &'static str {
    if matches!(backend, WorkflowBackendKind::HostNative) {
        if matches!(agent, AgentId::ClaudeCode) {
            return "Claude Dynamic Workflow (.js)";
        }
        if matches!(agent, AgentId::Kiro) {
            return "Kiro Declarative DAG (.workflow.yaml)";
        }
    }
    match agent {
        AgentId::GeminiCli => "Gemini CLI Command (.toml)",
        AgentId::OpenCode => "OpenCode Command (.md)",
        AgentId::Omp => "OMP Prompt Template (.md)",
        AgentId::Pi => "Pi Prompt Template (.md)",
        AgentId::Windsurf => "Windsurf Global Workflow (.md)",
        AgentId::Cline => "Cline Workflow (.md)",
        AgentId::RooCode => "Roo Slash Command (.md)",
        AgentId::Trae => "Trae Command (.md)",
        AgentId::Cursor => "Cursor Command (.md)",
        AgentId::Antigravity => "Antigravity Workflow Skill (SKILL.md)",
        AgentId::ClaudeCode | AgentId::Codex | AgentId::VsCodeCopilot | AgentId::Kiro => {
            "Manual Workflow Skill (SKILL.md)"
        }
        AgentId::ClaudeDesktop | AgentId::Zed => "Unsupported (MCP Only)",
    }
}

pub fn compile_workflow_for_agent(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    agent: AgentId,
    backend: WorkflowBackendKind,
    backup_check_only: bool,
) -> Result<CompiledWorkflowArtifact> {
    let _ = backup_check_only;
    let home = &paths.home_dir;
    let trigger_slug = format!("flow-{}", def.id);

    // 1. Host-Native pure DAG script output when `HostNative` is selected on native-DAG clients
    if backend == WorkflowBackendKind::HostNative {
        if agent == AgentId::ClaudeCode {
            let target = home
                .join(".claude")
                .join("workflows")
                .join(format!("{}.js", def.id));
            return Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Claude Dynamic Workflow (.js)",
                content: render_claude_js_workflow(def),
            });
        }
        if agent == AgentId::Kiro {
            let target = home
                .join(".kiro")
                .join("workflows")
                .join(format!("{}.workflow.yaml", def.id));
            return Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Kiro Declarative DAG (.workflow.yaml)",
                content: render_kiro_yaml_workflow(def),
            });
        }
    }

    // 2. Native Slash Command / Workflow formats per client ecosystem
    match agent {
        AgentId::GeminiCli => {
            let target = home
                .join(".gemini")
                .join("commands")
                .join(format!("{trigger_slug}.toml"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Gemini CLI Command (.toml)",
                content: render_gemini_toml_command(def),
            })
        }
        AgentId::OpenCode => {
            let target = paths
                .xdg_config_dir()
                .join("opencode")
                .join("commands")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "OpenCode Command (.md)",
                content: render_slash_markdown_command(def, "$ARGUMENTS"),
            })
        }
        AgentId::Omp => {
            let target = crate::adapters::omp::OmpAdapter::agent_dir(paths)
                .join("prompts")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "OMP Prompt Template (.md)",
                content: render_slash_markdown_command(def, "$ARGUMENTS"),
            })
        }
        AgentId::Pi => {
            let target = crate::adapters::pi::PiAdapter::agent_dir(paths)
                .join("prompts")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Pi Prompt Template (.md)",
                content: render_slash_markdown_command(def, "$ARGUMENTS"),
            })
        }
        AgentId::Windsurf => {
            let target = home
                .join(".codeium")
                .join("windsurf")
                .join("global_workflows")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Windsurf Global Workflow (.md)",
                content: render_slash_markdown_command(def, "<user-task>"),
            })
        }
        AgentId::Cline => {
            let target = home
                .join(".cline")
                .join("workflows")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Cline Workflow (.md)",
                content: render_slash_markdown_command(def, "<user-task>"),
            })
        }
        AgentId::RooCode => {
            let target = home
                .join(".roo")
                .join("commands")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Roo Slash Command (.md)",
                content: render_slash_markdown_command(def, "<user-task>"),
            })
        }
        AgentId::Trae => {
            let target = home
                .join(".trae")
                .join("commands")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Trae Command (.md)",
                content: render_slash_markdown_command(def, "<user-task>"),
            })
        }
        AgentId::Cursor => {
            let target = home
                .join(".cursor")
                .join("commands")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Cursor Command (.md)",
                content: render_slash_markdown_command(def, "<user-task>"),
            })
        }
        AgentId::ClaudeCode
        | AgentId::Codex
        | AgentId::Antigravity
        | AgentId::VsCodeCopilot
        | AgentId::Kiro => {
            let Some(skills_root) = adapter_for(agent).skills_dir(paths) else {
                bail!("客户端 `{}` 不支持本地工作流挂载", agent.display_name());
            };
            let target = skills_root.join(&trigger_slug).join("SKILL.md");
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: workflow_target_format_label(agent, backend),
                content: render_manual_workflow_skill_md_for_agent(def, &trigger_slug, agent),
            })
        }
        AgentId::ClaudeDesktop | AgentId::Zed => {
            bail!(
                "客户端 `{}` 仅支持 MCP 服务，不支持本地工作流命令文件",
                agent.display_name()
            )
        }
    }
}

/// Compiles or removes a workflow trigger on `agent` non-destructively, recording ownership and
/// SHA-256 hash inside `managed_workflows`.
#[allow(clippy::too_many_arguments)]
pub fn set_workflow_agent_enabled(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    reg_entry: &mut WorkflowRegistryEntry,
    managed_workflows: &mut BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
    backend: WorkflowBackendKind,
    backup_retention: usize,
    agent: AgentId,
    enabled: bool,
) -> Result<Option<PathBuf>> {
    if enabled {
        let artifact = compile_workflow_for_agent(paths, def, agent, backend, false)?;
        let owned = managed_workflows
            .get(&agent)
            .is_some_and(|m| m.contains_key(&def.id));
        if artifact.target_path.exists() && !owned {
            bail!(
                "目标工作流路径已存在外部未纳管文件（为保护现有文件未覆盖）：{}",
                artifact.target_path.display()
            );
        }
        let _ = atomic_write_with_backup(
            &artifact.target_path,
            &artifact.content,
            &paths.agent_backup_dir(agent),
            backup_retention,
        )?;
        let hash = sha256_hex(&artifact.content);
        managed_workflows.entry(agent).or_default().insert(
            def.id.clone(),
            ManagedWorkflowRecord {
                artifact_path: artifact.target_path.clone(),
                format: artifact.format_label.to_string(),
                content_hash: hash,
                updated_at: Utc::now(),
            },
        );
        reg_entry.agents.insert(agent);
        Ok(Some(artifact.target_path))
    } else {
        if let Some(agent_map) = managed_workflows.get_mut(&agent)
            && let Some(rec) = agent_map.remove(&def.id)
        {
            if rec.artifact_path.exists() {
                // If we created a `<skills>/flow-<id>/SKILL.md` wrapper folder, remove the wrapper folder cleanly
                if rec.artifact_path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md")
                    && let Some(parent) = rec.artifact_path.parent()
                    && parent
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("flow-"))
                {
                    let _ = remove_entry_no_follow(parent);
                } else {
                    let _ = remove_entry_no_follow(&rec.artifact_path);
                }
            }
            if agent_map.is_empty() {
                managed_workflows.remove(&agent);
            }
        }
        reg_entry.agents.remove(&agent);
        Ok(None)
    }
}

fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn escape_yaml_double_quoted(raw: &str) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    serde_json::to_string(&single_line)
        .unwrap_or_else(|_| format!("\"{}\"", single_line.replace('"', "'")))
}

fn render_stage_overview_markdown(def: &WorkflowDefinition) -> String {
    let mut lines = Vec::new();
    for (idx, s) in def.stages.iter().enumerate() {
        let role_tag = match (&s.pinned_agent, &s.role) {
            (Some(a), _) => format!("agent: `{}`", a.as_str()),
            (None, Some(r)) => format!("role: `{r}`"),
            (None, None) => "host interactive".to_string(),
        };
        let mut gates = Vec::new();
        if !s.inputs.is_empty() {
            gates.push(format!("inputs: `{}`", s.inputs.join("`, `")));
        }
        if !s.outputs.is_empty() {
            gates.push(format!("outputs: `{}`", s.outputs.join("`, `")));
        }
        if let Some(ref cmd) = s.check_command {
            gates.push(format!("verify: `{cmd}` (retries <= {})", s.max_retries));
        }
        if !s.transitions.is_empty() {
            let routes: Vec<String> = s
                .transitions
                .iter()
                .map(|t| format!("`{}` -> `{}`", t.match_pattern, t.goto))
                .collect();
            gates.push(format!("branch: {}", routes.join(", ")));
        }
        if s.require_approval {
            gates.push("human-approval-required".into());
        }
        let gate_str = if gates.is_empty() {
            String::new()
        } else {
            format!(" — [{}]", gates.join(" | "))
        };
        lines.push(format!(
            "{}. **{}** (`{}` · {}){}\n   {}",
            idx + 1,
            s.title,
            s.id,
            role_tag,
            gate_str,
            s.instruction
        ));
    }
    lines.join("\n")
}

fn render_manual_workflow_skill_md_for_agent(
    def: &WorkflowDefinition,
    trigger_slug: &str,
    agent: AgentId,
) -> String {
    let stages_md = render_stage_overview_markdown(def);
    let yaml_desc = escape_yaml_double_quoted(&def.description);
    // Antigravity hides `disable-model-invocation: true` skills from `<skills>` without exposing a
    // user `/flow-*` slash command; omit `disable-model-invocation` on Antigravity so it remains discoverable!
    let invocation_meta = if agent == AgentId::Antigravity {
        "user-invocable: true\n"
    } else {
        "user-invocable: true\ndisable-model-invocation: true\n"
    };
    format!(
        "---\n\
name: {trigger_slug}\n\
description: {yaml_desc}\n\
{invocation_meta}\
argument-hint: \"<task-description>\"\n\
---\n\n\
# {} (`{}`)\n\n\
{}\n\n\
## Deterministic Execution Protocol (`preen flow`)\n\n\
Do **not** skip stages, self-approve gates, or improvise agent selection. Follow Preen's deterministic state machine:\n\n\
1. Derive a concise 2-4 word `<short-kebab-slug>` from the user's task (`$ARGUMENTS`) and initialize the run:\n\
   ```sh\n\
   preen flow start {} --slug <short-kebab-slug> --task \"$ARGUMENTS\" --json\n\
   ```\n\
2. Follow the returned JSON stage contract:\n\
   - When `stage_kind` is `interactive`, discuss with the user in this chat (do NOT edit business code) and write `expected_outputs`.\n\
   - When `resolved_route` specifies a target `agent` / `model`, execute `preen flow step-run <slug> --json` (built-in Direct CLI / Custom Bridge) or dispatch to that exact agent & model.\n\
3. Advance past each stage strictly via:\n\
   ```sh\n\
   preen flow next <slug> --json\n\
   ```\n\
   - If `status == \"blocked_gate\"`, resolve the missing/tampered artifact or fix the failing `check_command` before retrying `preen flow next`.\n\
   - If `status == \"awaiting_approval\"`, **STOP immediately** and present the artifact to the user. **NEVER run `preen flow approve` yourself** (non-interactive AI subprocesses are rejected); wait for the user to approve in their terminal (`preen flow approve <slug>`) or in Preen Desktop before running `preen flow next <slug> --json`.\n\n\
## Stage Pipeline Reference\n\n\
{stages_md}\n",
        def.name, def.id, def.description, def.id
    )
}

fn render_slash_markdown_command(def: &WorkflowDefinition, arg_token: &str) -> String {
    let stages_md = render_stage_overview_markdown(def);
    let yaml_desc = escape_yaml_double_quoted(&def.description);
    format!(
        "---\n\
description: {yaml_desc}\n\
argument-hint: \"<task-description>\"\n\
---\n\n\
Execute Preen deterministic workflow `{}` ({}) for task: {arg_token}\n\n\
1. Derive a concise 2-4 word `<kebab-slug>` from the task and initialize state machine: `preen flow start {} --slug <kebab-slug> --task {:?} --json`\n\
2. At each step, obey the JSON `resolved_route` (`agent` + `model`), `required_inputs`, and `expected_outputs`. Run `preen flow step-run <slug> --json` for background delegated stages and `preen flow next <slug> --json` to verify gates and advance. When `status == \"awaiting_approval\"`, **STOP** and ask the human user to run `preen flow approve <slug>` in their terminal or click Approve in Preen Desktop (**never** run `preen flow approve` yourself).\n\n\
### Stages\n\
{stages_md}\n",
        def.id, def.name, def.id, arg_token
    )
}

fn render_gemini_toml_command(def: &WorkflowDefinition) -> String {
    let body = render_slash_markdown_command(def, "{{args}}").replace("'''", "\"\"\"");
    format!(
        "description = {:?}\nprompt = '''\n{}\n'''\n",
        def.description, body
    )
}

fn render_claude_js_workflow(def: &WorkflowDefinition) -> String {
    let mut out = format!(
        "// Generated by Preen Workflow Compiler — {}\n// Deterministic Dynamic Workflow for Claude Code / Pi / OMP\n\nexport default async function run(args) {{\n  const task = Array.isArray(args) ? args.join(' ') : String(args ?? '');\n  const slug = task.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 32) || 'run';\n  let contextAcc = `Task: ${{task}} (slug: ${{slug}})`;\n",
        def.name
    );
    for s in &def.stages {
        let escaped_inst = s
            .instruction
            .replace('\\', "\\\\")
            .replace('`', "\\`")
            .replace("${", "\\${")
            .replace("{{task}}", "${task}")
            .replace("{{slug}}", "${slug}");
        let worktree_opt = if s.worktree_isolation {
            ", isolation: 'worktree'"
        } else {
            ""
        };
        out.push_str(&format!(
            "\n  // Stage: {} ({})\n  const res_{} = await agent(`${{contextAcc}}\\n\\nStage [{}]: {}`, {{ label: {:?}{worktree_opt} }});\n  contextAcc += `\\n\\n[{} output]:\\n${{res_{}}}`;\n",
            s.title,
            s.id,
            s.id.replace('-', "_"),
            s.title,
            escaped_inst,
            s.title,
            s.id,
            s.id.replace('-', "_")
        ));
    }
    out.push_str("\n  return contextAcc;\n}\n");
    out
}

fn render_kiro_yaml_workflow(def: &WorkflowDefinition) -> String {
    let mut yaml = format!(
        "name: {}\ndescription: {:?}\ninputs:\n  task:\n    type: string\nsteps:\n",
        def.id, def.description
    );
    for s in &def.stages {
        yaml.push_str(&format!(
            "  - type: step\n    id: {}\n    prompt: {:?}\n",
            s.id,
            format!("[{}] {} (Task: {{{{task}}}})", s.title, s.instruction)
        ));
    }
    yaml
}

/// Also generates the global Preen Routing Policy Skill (`~/.agents/skills/preen-routing-policy/SKILL.md`)
/// so any host Coordinator session knows how to query `preen route pick --role <role> --json` even
/// outside a multi-stage workflow!
pub fn sync_global_routing_policy_skill(
    paths: &PreenPaths,
    routing: &RoutingPolicyConfig,
) -> Result<PathBuf> {
    let skill_dir = paths.skills_store_dir().join("preen-routing-policy");
    fs::create_dir_all(&skill_dir)?;
    let mut role_bullets = Vec::new();
    for (role_id, rcfg) in &routing.roles {
        let intents = if rcfg.match_intents.is_empty() {
            String::new()
        } else {
            format!(" (intents: `{}`)", rcfg.match_intents.join("`, `"))
        };
        role_bullets.push(format!("- **`{role_id}`**: {}{intents}", rcfg.description));
    }
    let roles_md = if role_bullets.is_empty() {
        "- `fast`, `design`, `code`, `review`".to_string()
    } else {
        role_bullets.join("\n")
    };

    let content = format!(
        "---\n\
name: preen-routing-policy\n\
description: \"Deterministic multi-agent & model routing rules managed by Preen. Consult via `preen route pick --role <role> --json` before delegating sub-tasks or choosing between fast, design, code, and review agents/models, and report HTTP 429 rate limits via `preen quota cooldown`.\"\n\
---\n\n\
# Preen Deterministic Multi-Agent & Quota Routing Policy\n\n\
Before spawning a worker agent or delegating a task across local AI CLIs, resolve the user's active routing & live quota policy deterministically:\n\n\
```sh\n\
preen route pick --role <fast|design|code|review> --json\n\
```\n\n\
## Configured Semantic Roles\n\
{roles_md}\n\n\
## Rate-Limit & Quota Self-Healing\n\
If any agent or model encounters HTTP 429 / quota exhaustion, immediately record a cooldown and re-pick the next available fallback:\n\
```sh\n\
preen quota cooldown --model <model-id> --for 30m --reason \"429 rate limit\"\n\
preen route pick --role <role> --json\n\
```\n"
    );
    let md_path = skill_dir.join("SKILL.md");
    atomic_write_str(&md_path, &content)?;
    Ok(md_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::provider_quota::{QuotaWindowKind, RoleCandidateRule, RoutingRoleConfig};
    use tempfile::TempDir;

    fn sample_spec_workflow() -> WorkflowDefinition {
        WorkflowDefinition {
            id: "spec-driven-dev".into(),
            name: "Spec Driven Dev".into(),
            description: "Test fixture workflow".into(),
            tags: vec!["sop".into()],
            stages: vec![
                WorkflowStage {
                    id: "triage".into(),
                    title: "Triage".into(),
                    kind: WorkflowStageKind::Triage,
                    role: Some("fast".into()),
                    pinned_agent: None,
                    pinned_model: None,
                    instruction: "Triage".into(),
                    inputs: Vec::new(),
                    outputs: Vec::new(),
                    check_command: None,
                    on_fail_goto: None,
                    transitions: Vec::new(),
                    next_stage: None,
                    max_retries: 1,
                    require_approval: false,
                    worktree_isolation: false,
                },
                WorkflowStage {
                    id: "discuss".into(),
                    title: "Discuss".into(),
                    kind: WorkflowStageKind::Interactive,
                    role: None,
                    pinned_agent: None,
                    pinned_model: None,
                    instruction: "Discuss".into(),
                    inputs: Vec::new(),
                    outputs: vec![".preen/flow/{{slug}}/01-requirements.md".into()],
                    check_command: None,
                    on_fail_goto: None,
                    transitions: Vec::new(),
                    next_stage: None,
                    max_retries: 1,
                    require_approval: true,
                    worktree_isolation: false,
                },
                WorkflowStage {
                    id: "spec_doc".into(),
                    title: "Spec".into(),
                    kind: WorkflowStageKind::Task,
                    role: Some("design".into()),
                    pinned_agent: None,
                    pinned_model: None,
                    instruction: "Spec".into(),
                    inputs: vec![".preen/flow/{{slug}}/01-requirements.md".into()],
                    outputs: vec!["docs/specs/{{slug}}.md".into()],
                    check_command: None,
                    on_fail_goto: None,
                    transitions: Vec::new(),
                    next_stage: None,
                    max_retries: 2,
                    require_approval: true,
                    worktree_isolation: false,
                },
                WorkflowStage {
                    id: "implement".into(),
                    title: "Implement".into(),
                    kind: WorkflowStageKind::Task,
                    role: Some("code".into()),
                    pinned_agent: None,
                    pinned_model: None,
                    instruction: "Implement".into(),
                    inputs: vec!["docs/specs/{{slug}}.md".into()],
                    outputs: Vec::new(),
                    check_command: None,
                    on_fail_goto: None,
                    transitions: Vec::new(),
                    next_stage: None,
                    max_retries: 3,
                    require_approval: false,
                    worktree_isolation: true,
                },
                WorkflowStage {
                    id: "verify_tests".into(),
                    title: "Verify".into(),
                    kind: WorkflowStageKind::Verify,
                    role: Some("review".into()),
                    pinned_agent: None,
                    pinned_model: None,
                    instruction: "Verify".into(),
                    inputs: vec!["docs/specs/{{slug}}.md".into()],
                    outputs: Vec::new(),
                    check_command: Some("test -f tests_green.flag".into()),
                    on_fail_goto: Some("implement".into()),
                    transitions: Vec::new(),
                    next_stage: None,
                    max_retries: 3,
                    require_approval: false,
                    worktree_isolation: false,
                },
                WorkflowStage {
                    id: "deliver".into(),
                    title: "Deliver".into(),
                    kind: WorkflowStageKind::Task,
                    role: Some("fast".into()),
                    pinned_agent: None,
                    pinned_model: None,
                    instruction: "Deliver".into(),
                    inputs: vec!["docs/specs/{{slug}}.md".into()],
                    outputs: vec![".preen/flow/{{slug}}/05-delivery.md".into()],
                    check_command: None,
                    on_fail_goto: None,
                    transitions: Vec::new(),
                    next_stage: None,
                    max_retries: 1,
                    require_approval: false,
                    worktree_isolation: false,
                },
            ],
        }
    }

    fn sample_routing_config() -> (
        BTreeMap<String, ProviderConfig>,
        BTreeMap<String, ModelConfig>,
        RoutingPolicyConfig,
    ) {
        let providers = BTreeMap::from([
            (
                "deepseek-api".into(),
                ProviderConfig {
                    name: "DeepSeek".into(),
                    window_kind: QuotaWindowKind::Payg,
                    window_hours: 24,
                    bound_agents: [ManagedAgentId::Omp].into_iter().collect(),
                    probe_command: None,
                    enabled: true,
                    notes: None,
                },
            ),
            (
                "google-ai-pro".into(),
                ProviderConfig {
                    name: "Google".into(),
                    window_kind: QuotaWindowKind::Rolling,
                    window_hours: 24,
                    bound_agents: [ManagedAgentId::Antigravity].into_iter().collect(),
                    probe_command: None,
                    enabled: true,
                    notes: None,
                },
            ),
            (
                "openai-pro".into(),
                ProviderConfig {
                    name: "OpenAI".into(),
                    window_kind: QuotaWindowKind::Rolling,
                    window_hours: 5,
                    bound_agents: [ManagedAgentId::Codex].into_iter().collect(),
                    probe_command: None,
                    enabled: true,
                    notes: None,
                },
            ),
        ]);
        let models = BTreeMap::from([
            (
                "deepseek/deepseek-chat-flash".into(),
                ModelConfig {
                    provider: "deepseek-api".into(),
                    display_name: None,
                    roles: vec!["fast".into()],
                    priority: 100,
                    preferred_agents: vec![ManagedAgentId::Omp],
                    enabled: true,
                },
            ),
            (
                "gemini-3-pro".into(),
                ModelConfig {
                    provider: "google-ai-pro".into(),
                    display_name: None,
                    roles: vec!["design".into(), "review".into()],
                    priority: 100,
                    preferred_agents: vec![ManagedAgentId::Antigravity],
                    enabled: true,
                },
            ),
            (
                "gpt-6.3-astra".into(),
                ModelConfig {
                    provider: "openai-pro".into(),
                    display_name: None,
                    roles: vec!["code".into()],
                    priority: 100,
                    preferred_agents: vec![ManagedAgentId::Codex],
                    enabled: true,
                },
            ),
        ]);
        let roles = BTreeMap::from([
            (
                "fast".into(),
                RoutingRoleConfig {
                    description: "Fast".into(),
                    match_intents: Vec::new(),
                    candidates: vec![RoleCandidateRule {
                        agent: ManagedAgentId::Omp,
                        model: Some("deepseek/deepseek-chat-flash".into()),
                        provider: Some("deepseek-api".into()),
                    }],
                },
            ),
            (
                "design".into(),
                RoutingRoleConfig {
                    description: "Design".into(),
                    match_intents: Vec::new(),
                    candidates: vec![RoleCandidateRule {
                        agent: ManagedAgentId::Antigravity,
                        model: Some("gemini-3-pro".into()),
                        provider: Some("google-ai-pro".into()),
                    }],
                },
            ),
            (
                "code".into(),
                RoutingRoleConfig {
                    description: "Code".into(),
                    match_intents: Vec::new(),
                    candidates: vec![RoleCandidateRule {
                        agent: ManagedAgentId::Codex,
                        model: Some("gpt-6.3-astra".into()),
                        provider: Some("openai-pro".into()),
                    }],
                },
            ),
            (
                "review".into(),
                RoutingRoleConfig {
                    description: "Review".into(),
                    match_intents: Vec::new(),
                    candidates: vec![RoleCandidateRule {
                        agent: ManagedAgentId::Antigravity,
                        model: Some("gemini-3-pro".into()),
                        provider: Some("google-ai-pro".into()),
                    }],
                },
            ),
        ]);
        (
            providers,
            models,
            RoutingPolicyConfig {
                backend: WorkflowBackendKind::DirectCli,
                bridge_command_template: None,
                roles,
            },
        )
    }

    #[test]
    fn workflow_state_machine_enforces_artifact_approval_and_test_retry_loop() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("demo-repo");
        fs::create_dir_all(&ws).unwrap();

        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let wf = sample_spec_workflow();

        // Start run -> stage 0 (`triage`, role = fast -> omp + deepseek-flash)
        let d0 = start_workflow_run(
            &ws,
            &wf,
            "auth-api",
            "Implement JWT refresh endpoint",
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(d0.stage_id, "triage");
        assert_eq!(
            d0.resolved_route.as_ref().unwrap().agent,
            ManagedAgentId::Omp
        );

        // Advance 0 -> 1 (`discuss`)
        let d1 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d1.stage_id, "discuss");

        // Try advancing `discuss` BEFORE writing `01-requirements.md` -> BLOCKED!
        let blocked_out = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(blocked_out.status, FlowRunStatus::BlockedGate);
        assert_eq!(blocked_out.stage_id, "discuss");

        // Write `01-requirements.md`, try advancing BEFORE human approval -> AwaitingApproval!
        let req_file = ws.join(".preen/flow/auth-api/01-requirements.md");
        atomic_write_str(&req_file, "# Confirmed Requirements\n").unwrap();
        let awaiting = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(awaiting.status, FlowRunStatus::AwaitingApproval);

        // Approve `discuss` -> advances to `spec_doc` (routed to `design` -> Antigravity!)
        approve_current_stage(&ws, "auth-api").unwrap();
        let d2 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d2.stage_id, "spec_doc");
        assert_eq!(
            d2.resolved_route.as_ref().unwrap().agent,
            ManagedAgentId::Antigravity
        );

        // Complete & approve `spec_doc` -> advances to `implement` (routed to `code` -> Codex!)
        atomic_write_str(&ws.join("docs/specs/auth-api.md"), "# API Spec\n").unwrap();
        approve_current_stage(&ws, "auth-api").unwrap();
        let d3 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d3.stage_id, "implement");
        assert_eq!(
            d3.resolved_route.as_ref().unwrap().agent,
            ManagedAgentId::Codex
        );

        // Advance `implement` -> `verify_tests`
        let d4 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d4.stage_id, "verify_tests");

        // Run `verify_tests` WITHOUT `tests_green.flag` -> automatically rolls back to `implement`!
        let rolled_back = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(rolled_back.stage_id, "implement");
        assert!(
            rolled_back
                .blocker
                .as_deref()
                .unwrap()
                .contains("已自动打回")
        );

        // Fix test, advance `implement` -> `verify_tests` -> `deliver` (OMP Flash) -> Completed!
        atomic_write_str(&ws.join("tests_green.flag"), "ok").unwrap();
        let _ = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        let d5 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d5.stage_id, "deliver");
        assert_eq!(
            d5.resolved_route.as_ref().unwrap().agent,
            ManagedAgentId::Omp
        );

        atomic_write_str(&ws.join(".preen/flow/auth-api/05-delivery.md"), "# Done\n").unwrap();
        let done = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(done.status, FlowRunStatus::Completed);
    }

    #[test]
    fn workflow_compiler_mounts_and_unmounts_across_heterogeneous_agents() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let wf = sample_spec_workflow();
        let mut reg = WorkflowRegistryEntry::default();
        let mut ledger_map = BTreeMap::new();

        // 1. Gemini CLI -> `.gemini/commands/flow-spec-driven-dev.toml`
        let gem_path = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            WorkflowBackendKind::DirectCli,
            5,
            AgentId::GeminiCli,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(gem_path.ends_with(".gemini/commands/flow-spec-driven-dev.toml"));
        assert!(
            fs::read_to_string(&gem_path)
                .unwrap()
                .contains("prompt = '''")
        );

        // 2. Claude Code in HostNative mode -> `.claude/workflows/spec-driven-dev.js`
        let claude_js = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            WorkflowBackendKind::HostNative,
            5,
            AgentId::ClaudeCode,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(claude_js.ends_with(".claude/workflows/spec-driven-dev.js"));
        assert!(
            fs::read_to_string(&claude_js)
                .unwrap()
                .contains("await agent(")
        );

        // 3. Antigravity -> `.gemini/antigravity/skills/flow-spec-driven-dev/SKILL.md`
        //    (omits `disable-model-invocation: true` so Antigravity discovers it in `<skills>`)
        let agy_skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            WorkflowBackendKind::DirectCli,
            5,
            AgentId::Antigravity,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(agy_skill.ends_with("flow-spec-driven-dev/SKILL.md"));
        assert!(
            !fs::read_to_string(&agy_skill)
                .unwrap()
                .contains("disable-model-invocation: true")
        );

        // 3b. Codex -> `.codex/skills/flow-spec-driven-dev/SKILL.md` (includes `disable-model-invocation: true`)
        let codex_skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            WorkflowBackendKind::DirectCli,
            5,
            AgentId::Codex,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(
            fs::read_to_string(&codex_skill)
                .unwrap()
                .contains("disable-model-invocation: true")
        );

        // Disable all four -> cleans up cleanly
        for a in [
            AgentId::GeminiCli,
            AgentId::ClaudeCode,
            AgentId::Antigravity,
            AgentId::Codex,
        ] {
            set_workflow_agent_enabled(
                &paths,
                &wf,
                &mut reg,
                &mut ledger_map,
                WorkflowBackendKind::DirectCli,
                5,
                a,
                false,
            )
            .unwrap();
        }
        assert!(!gem_path.exists());
        assert!(!claude_js.exists());
        assert!(!agy_skill.exists());
        assert!(reg.agents.is_empty());
        assert!(ledger_map.is_empty());
    }

    #[test]
    fn codex_exec_capabilities_adapt_modern_and_legacy_cli_flags() {
        // 1. Modern `codex-cli 0.178.0` help output (`-m`, `--approve-for-me`, `--worktree`, `--trust`, `--skip-git-repo-check`)
        let modern_help = r#"
Run Codex non-interactively
Options:
  -c, --config <key=value>  Deprecated. Override a legacy configuration key.
  -m, --model <MODEL>       Model the agent should use
  -s, --sandbox <SANDBOX_MODE>
      --approve-for-me      Route approval requests through automatic review using the workspace-write sandbox
      --worktree            Run the session in a new managed Git worktree
      --skip-git-repo-check Allow running Codex outside a Git repository
      --trust               Save trust for this project and future chats
"#;
        let modern = CodexExecCapabilities::from_help_text(modern_help);
        assert!(modern.has_model_flag);
        assert!(modern.has_approve_for_me);
        assert!(modern.has_worktree);
        assert!(modern.has_trust);

        let args_git_wt = modern.build_exec_args(Some("gpt-6.3-astra"), true, true, "do task");
        assert_eq!(
            args_git_wt,
            vec![
                "exec",
                "-m",
                "gpt-6.3-astra",
                "--approve-for-me",
                "--trust",
                "--worktree",
                "do task"
            ]
        );

        // Outside a Git repo: omits `--worktree` and adds `--skip-git-repo-check`
        let args_non_git = modern.build_exec_args(Some("gpt-6.3-astra"), true, false, "do task");
        assert_eq!(
            args_non_git,
            vec![
                "exec",
                "-m",
                "gpt-6.3-astra",
                "--approve-for-me",
                "--trust",
                "--skip-git-repo-check",
                "do task"
            ]
        );

        // 2. Legacy `codex-cli` with `-c`, `--full-auto`, `-s` (no `--model` on exec, no `--approve-for-me`, no `--worktree`)
        let legacy_full_auto_help = r#"
Usage: codex exec [OPTIONS] [PROMPT]
Options:
  -c, --config <key=value>
      --full-auto
  -s, --sandbox <MODE>
"#;
        let legacy_fa = CodexExecCapabilities::from_help_text(legacy_full_auto_help);
        assert!(!legacy_fa.has_model_flag);
        assert!(legacy_fa.has_config_flag);
        assert!(legacy_fa.has_full_auto);
        let legacy_fa_args =
            legacy_fa.build_exec_args(Some("gpt-5.6-codex"), true, true, "fix bug");
        assert_eq!(
            legacy_fa_args,
            vec![
                "exec",
                "-c",
                "model=\"gpt-5.6-codex\"",
                "--full-auto",
                "fix bug"
            ]
        );

        // 3. Intermediate `codex-cli` with `-m` and `-s` (no `--approve-for-me`, no `--full-auto`)
        let mid_help = r#"
Options:
  -m, --model <MODEL>
  -s, --sandbox <SANDBOX_MODE>
      --skip-git-repo-check
"#;
        let mid = CodexExecCapabilities::from_help_text(mid_help);
        let mid_args = mid.build_exec_args(Some("gpt-6.2-sol"), false, false, "refactor");
        assert_eq!(
            mid_args,
            vec![
                "exec",
                "-m",
                "gpt-6.2-sol",
                "-s",
                "workspace-write",
                "--skip-git-repo-check",
                "refactor"
            ]
        );
    }

    #[test]
    fn workflow_validation_blocks_path_traversal_task_shell_injection_and_quotes_bridge_args() {
        let mut bad_traversal = sample_spec_workflow();
        bad_traversal.stages[1].outputs = vec!["../../etc/passwd".into()];
        assert!(bad_traversal.validate().is_err());

        let mut bad_abs = sample_spec_workflow();
        bad_abs.stages[1].outputs = vec!["/tmp/outside.md".into()];
        assert!(bad_abs.validate().is_err());

        let mut bad_task_in_cmd = sample_spec_workflow();
        bad_task_in_cmd.stages[4].check_command = Some("echo {{task}}".into());
        assert!(bad_task_in_cmd.validate().is_err());

        let mut bad_task_in_out = sample_spec_workflow();
        bad_task_in_out.stages[1].outputs = vec![".preen/flow/{{task}}/out.md".into()];
        assert!(bad_task_in_out.validate().is_err());

        // Verify shell quoting neutralizes spaces and metacharacters in CustomBridge substitution
        let rendered = render_custom_bridge_command(
            "orca-ide dispatch --agent {agent} --model {model} --prompt-file {prompt_file} --cwd {cwd}",
            "codex",
            "gpt-6.3-astra; rm -rf /",
            "/home/user/My Projects/.preen/flow/s/prompt-code.md",
            "/home/user/My Projects/repo$(whoami)",
            "true",
            "demo-slug",
            "implement",
        );
        if !cfg!(target_os = "windows") {
            assert!(rendered.contains("'gpt-6.3-astra; rm -rf /'"));
            assert!(rendered.contains("'/home/user/My Projects/.preen/flow/s/prompt-code.md'"));
            assert!(rendered.contains("'/home/user/My Projects/repo$(whoami)'"));
        }
    }

    #[test]
    fn workflow_blank_creation_import_and_managed_delete_cleanup_artifacts() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        assert!(crate::core::provider_quota::validate_model_id("deepseek/deepseek-chat").is_ok());
        assert!(crate::core::provider_quota::validate_model_id("gpt-5:latest").is_ok());
        assert!(crate::core::provider_quota::validate_model_id("bad model id").is_err());

        let def = new_blank_workflow_definition(
            "custom-flow",
            "Custom Flow",
            "User-created flow",
            vec!["custom".into()],
        )
        .unwrap();
        let saved_path = save_workflow_definition(&paths, &def).unwrap();
        assert!(saved_path.is_file());

        let mut workflows_reg = BTreeMap::new();
        let mut managed_workflows = BTreeMap::new();
        let reg_entry = workflows_reg
            .entry("custom-flow".to_string())
            .or_insert_with(WorkflowRegistryEntry::default);
        let compiled = set_workflow_agent_enabled(
            &paths,
            &def,
            reg_entry,
            &mut managed_workflows,
            WorkflowBackendKind::DirectCli,
            3,
            AgentId::Codex,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(compiled.exists());

        // Export to external file without extension (auto-adds `.toml`), then import into another root
        let export_target = tmp.path().join("exported-custom-flow");
        let exported_path = export_workflow_toml_file(&def, &export_target).unwrap();
        assert_eq!(
            exported_path.extension().and_then(|e| e.to_str()),
            Some("toml")
        );
        assert!(exported_path.is_file());

        let tmp2 = TempDir::new().unwrap();
        let paths2 = PreenPaths::for_root(tmp2.path());
        let (imported, imported_path) = import_workflow_toml_file(&paths2, &exported_path).unwrap();
        assert_eq!(imported.id, "custom-flow");
        assert!(imported_path.is_file());

        // Delete unmounts compiled trigger and removes TOML
        delete_managed_workflow(
            &paths,
            "custom-flow",
            &mut workflows_reg,
            &mut managed_workflows,
            WorkflowBackendKind::DirectCli,
            3,
            true,
        )
        .unwrap();
        assert!(!compiled.exists());
        assert!(!saved_path.exists());
        assert!(!workflows_reg.contains_key("custom-flow"));
        assert!(managed_workflows.is_empty());
    }
}
