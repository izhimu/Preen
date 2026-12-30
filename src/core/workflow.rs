//! Deterministic Stage DAG sidecar, cross-client trigger compiler, and semantic route resolver.
//! Preen owns definitions, prompts, gates, and project-local state; hosts own agent execution.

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
            resolve_role_route,
        },
    },
    i18n::Language,
    platform::{
        PreenPaths, acquire_exclusive_file_lock, atomic_write_str, atomic_write_with_backup,
        configure_hidden_process, is_link_or_junction, remove_entry_no_follow,
        run_command_with_timeout, validate_safe_slug,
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
    /// Per-client compile mode override (`compact`/`summary`/`detail`/`full`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_compile_modes: BTreeMap<AgentId, String>,
}

/// Ledger record in `state.json` tracking compiled workflow trigger artifacts written by Preen.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ManagedWorkflowRecord {
    pub artifact_path: PathBuf,
    pub format: String,
    pub content_hash: String,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_hash: Option<String>,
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
    /// Ask the external host to execute this stage in an isolated worktree.
    #[serde(default)]
    pub worktree_isolation: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_instruction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_instruction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline_constraints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_constraints_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_mode_hint: Option<String>,
}

impl WorkflowDefinition {
    pub fn definition_hash(&self) -> String {
        serde_json::to_vec(self)
            .map(|b| {
                let mut h = Sha256::new();
                h.update(&b);
                format!("{:x}", h.finalize())
            })
            .unwrap_or_default()
    }

    pub fn is_split_prompt_definition(&self) -> bool {
        self.host_protocol.is_some()
            || self.stages.iter().any(|st| {
                st.host_instruction.is_some()
                    || st.worker_instruction.is_some()
                    || st.summary.is_some()
            })
    }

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

// Gate commands are executable. Only load snapshots from the user's trusted store.
pub fn cache_run_definition(paths: &PreenPaths, def: &WorkflowDefinition) -> Result<()> {
    def.validate()?;
    let dir = paths.data_dir.join("flow-definitions");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", def.definition_hash()));
    let body = serde_json::to_string(def)?;
    if fs::read_to_string(&path).ok().as_deref() != Some(&body) {
        atomic_write_str(&path, &body)?;
    }
    Ok(())
}

pub fn load_run_definition(paths: &PreenPaths, state: &FlowRunState) -> Result<WorkflowDefinition> {
    let hash = state.definition_hash.as_deref().context(
        "旧实例未固定工作流，请用 preen flow pin <slug> --from <原版.toml> 绑定可信定义",
    )?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("无效的工作流摘要");
    }
    let path = paths
        .data_dir
        .join("flow-definitions")
        .join(format!("{hash}.json"));
    let raw = fs::read(&path).with_context(|| {
        format!(
            "缺少工作流快照 {}，请用 flow pin --from 恢复原版",
            path.display()
        )
    })?;
    let def: WorkflowDefinition = serde_json::from_slice(&raw)?;
    def.validate()?;
    check_run_definition(state, &def)?;
    Ok(def)
}

fn check_run_definition(state: &FlowRunState, def: &WorkflowDefinition) -> Result<()> {
    if state.workflow_id != def.id {
        bail!("状态工作流与定义不匹配");
    }
    if let Some(hash) = &state.definition_hash
        && *hash != def.definition_hash()
    {
        bail!("工作流快照摘要不匹配，拒绝切换运行中的工作流");
    }
    Ok(())
}

pub fn pin_run_definition(
    paths: &PreenPaths,
    workspace: &Path,
    slug: &str,
    def: &WorkflowDefinition,
) -> Result<String> {
    let workspace = canonical_existing_dir(workspace, "状态工作区")?;
    let dir = secure_flow_run_dir(&workspace, slug, false)?;
    let _guard = acquire_exclusive_file_lock(&secure_flow_lock_path(&dir)?)?;
    let mut state = load_flow_run_state(&workspace, slug)?;
    check_run_definition(&state, def)?;
    if def
        .stages
        .get(state.current_stage_index)
        .is_none_or(|stage| {
            state
                .current_stage_id
                .as_ref()
                .is_some_and(|id| id != &stage.id)
        })
    {
        bail!("原版定义与当前阶段不匹配");
    }
    cache_run_definition(paths, def)?;
    let hash = def.definition_hash();
    state.definition_hash = Some(hash.clone());
    save_flow_run_state_unlocked(&workspace, slug, &state)?;
    Ok(hash)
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
            worktree_isolation: false,
            host_instruction: None,
            worker_instruction: None,
            summary: None,
        }],
        host_protocol: None,
        offline_summary: None,
        offline_constraints: Vec::new(),
        offline_constraints_ref: None,
        compile_mode_hint: None,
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
                    worktree_isolation: false,
                    host_instruction: None,
                    worker_instruction: None,
                    summary: None,
                }],
                host_protocol: None,
                offline_summary: None,
                offline_constraints: Vec::new(),
                offline_constraints_ref: None,
                compile_mode_hint: None,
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
        set_workflow_agent_enabled(
            paths,
            &def,
            &mut unmount_entry,
            managed_workflows,
            backup_retention,
            agent,
            false,
        )?;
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
    #[serde(alias = "awaiting_approval")]
    Running,
    BlockedGate,
    Completed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StagePromptRecord {
    pub stage_id: String,
    pub visit_count: u32,
    pub artifact_root: PathBuf,
    pub input_hashes: BTreeMap<String, String>,
    pub content_hash: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FlowRunState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_hash: Option<String>,
    pub workflow_id: String,
    pub slug: String,
    pub task: String,
    /// State and lock files always live here, even when artifacts use an external worktree.
    #[serde(default)]
    pub state_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_root: Option<PathBuf>,
    pub current_stage_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_stage_id: Option<String>,
    pub status: FlowRunStatus,
    #[serde(default)]
    pub retry_counts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub visit_counts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stage_prompts: BTreeMap<String, StagePromptRecord>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub checks_skipped_stages: BTreeSet<String>,
    /// Compatibility marker set only when reading a pre-sidecar state record.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub legacy_worktree_fallback: bool,
    /// SHA-256 hashes of finalized upstream stage outputs (e.g. `01-design.md`, `verify.sh`)
    /// locked against downstream tampering or deletion by coding sub-agents.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub locked_artifact_hashes: BTreeMap<String, String>,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gate_error: Option<String>,
}

/// Structured sidecar contract emitted by `start`, `status`, `prompt`, and `next`.
/// Hosts execute agents; Preen only resolves routes, writes prompts, and verifies gates.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FlowStepDispatch {
    pub definition_hash: Option<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub execution_guidance: &'static str,
    pub workflow_id: String,
    pub slug: String,
    pub status: FlowRunStatus,
    pub stage_index: usize,
    pub total_stages: usize,
    pub stage_id: String,
    pub stage_title: String,
    pub stage_kind: WorkflowStageKind,
    pub execution_mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_route: Option<ResolvedRoute>,
    pub rendered_instruction: String,
    pub required_inputs: Vec<String>,
    pub expected_outputs: Vec<String>,
    pub worktree_isolation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_command_preview: Option<String>,
    /// Rollback or gate details; not every notice is a current blocker.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks_skipped_stages: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_error: Option<String>,
    /// Only conditions currently preventing execution or advancement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
}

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
    let normalized = trimmed.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute()
        || normalized.starts_with('/')
        || path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("拒绝越界或绝对产物路径（必须为工作区内的相对路径且不含 `..`）：`{rel}`");
    }
    let parts: Vec<String> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(value) => Some(value.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if parts.len() >= 4
        && parts[0] == ".preen"
        && parts[1] == "flow"
        && (parts[3].starts_with("prompt-")
            || matches!(parts[3].as_str(), "state.json" | ".state.lock"))
    {
        bail!("产物路径不能使用 Preen 控制文件 `state.json`、`.state.lock` 或 `prompt-*`：`{rel}`");
    }
    Ok(path.to_path_buf())
}

fn canonical_existing_dir(path: &Path, label: &str) -> Result<PathBuf> {
    let canonical = fs::canonicalize(path)
        .with_context(|| format!("{label} 不存在或无法解析：{}", path.display()))?;
    if !fs::metadata(&canonical).is_ok_and(|meta| meta.is_dir()) {
        bail!("{label} 不是目录：{}", canonical.display());
    }
    Ok(canonical)
}

/// Resolves `.preen/flow/<slug>` without following links at any component.
fn secure_flow_run_dir(workspace_dir: &Path, slug: &str, create: bool) -> Result<PathBuf> {
    validate_safe_slug(slug)?;
    let workspace = canonical_existing_dir(workspace_dir, "状态工作区")?;
    let mut current = workspace.clone();
    for component in [".preen", "flow", slug] {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_or_junction(&meta) || !meta.is_dir() {
                    bail!(
                        "状态目录包含符号链接或非目录组件，拒绝访问：{}",
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
                fs::create_dir(&current)
                    .with_context(|| format!("创建状态目录失败：{}", current.display()))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                bail!("工作流运行实例 `{slug}` 不存在：{}", current.display());
            }
            Err(error) => return Err(error).context("读取状态目录元数据失败"),
        }
        let canonical = fs::canonicalize(&current).context("解析状态目录失败")?;
        if !canonical.starts_with(&workspace) {
            bail!("状态目录越出工作区：{}", current.display());
        }
        current = canonical;
    }
    Ok(current)
}

fn secure_flow_lock_path(run_dir: &Path) -> Result<PathBuf> {
    let path = run_dir.join(".state.lock");
    if let Ok(meta) = fs::symlink_metadata(&path)
        && (is_link_or_junction(&meta) || !meta.is_file())
    {
        bail!("锁文件是符号链接或非普通文件：{}", path.display());
    }
    Ok(path)
}

/// Returns an existing regular file only when every path component is no-follow and contained.
fn secure_existing_artifact(root: &Path, rel: &Path) -> Result<Option<PathBuf>> {
    let root = canonical_existing_dir(root, "产物根目录")?;
    let mut current = root.clone();
    let components: Vec<_> = rel.components().collect();
    for (idx, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            bail!("产物路径包含非法组件：{}", rel.display());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_or_junction(&meta) {
                    bail!("产物路径包含符号链接，拒绝访问：{}", current.display());
                }
                if idx + 1 < components.len() && !meta.is_dir() {
                    bail!("产物父路径不是目录：{}", current.display());
                }
                if idx + 1 == components.len() && !meta.is_file() {
                    bail!("产物不是普通文件：{}", current.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("读取产物元数据失败"),
        }
        let canonical = fs::canonicalize(&current).context("解析产物路径失败")?;
        if !canonical.starts_with(&root) {
            bail!("产物路径越出根目录：{}", current.display());
        }
        current = canonical;
    }
    Ok(Some(current))
}

fn secure_required_artifact(root: &Path, rel: &Path) -> Result<PathBuf> {
    secure_existing_artifact(root, rel)?
        .with_context(|| format!("必需产物不存在或为空：`{}`", rel.display()))
}

fn secure_nonempty_artifact(root: &Path, rel: &Path) -> Result<PathBuf> {
    let path = secure_required_artifact(root, rel)?;
    if !fs::metadata(&path).is_ok_and(|meta| meta.len() > 0) {
        bail!("必需产物为空：`{}`", rel.display());
    }
    Ok(path)
}

/// Archives one regular file without following parent links; rename failures are fatal.
fn archive_artifact(root: &Path, rel: &Path, generation: u32) -> Result<PathBuf> {
    let source = secure_required_artifact(root, rel)?;
    let parent = rel.parent().unwrap_or_else(|| Path::new(""));
    let mut parent_path = root.to_path_buf();
    for component in parent.components() {
        parent_path.push(component.as_os_str());
        let meta = fs::symlink_metadata(&parent_path).context("读取归档父目录失败")?;
        if is_link_or_junction(&meta) || !meta.is_dir() {
            bail!("归档父目录包含符号链接或非目录：{}", parent_path.display());
        }
        let canonical_parent = fs::canonicalize(&parent_path).context("解析归档父目录失败")?;
        let canonical_root = canonical_existing_dir(root, "归档根目录")?;
        if !canonical_parent.starts_with(&canonical_root) {
            bail!("归档目录越出根目录：{}", parent_path.display());
        }
        parent_path = canonical_parent;
    }
    let file_name = rel
        .file_name()
        .and_then(|name| name.to_str())
        .context("归档文件名非法")?;
    let mut suffix = generation;
    loop {
        let archive = parent_path.join(format!("{file_name}.attempt-{suffix}"));
        if let Ok(meta) = fs::symlink_metadata(&archive) {
            if is_link_or_junction(&meta) {
                bail!("归档目标是符号链接：{}", archive.display());
            }
            suffix = suffix.checked_add(1).context("归档序号溢出")?;
            continue;
        }
        fs::rename(&source, &archive).with_context(|| {
            format!(
                "归档产物失败：{} -> {}",
                source.display(),
                archive.display()
            )
        })?;
        return Ok(archive);
    }
}

fn render_safe_slug_vars(raw: &str, slug: &str) -> String {
    raw.replace("{{slug}}", slug)
        .replace("{{feature_slug}}", slug)
}

fn render_instruction_vars(raw: &str, slug: &str, task: &str) -> String {
    render_safe_slug_vars(raw, slug).replace("{{task}}", task)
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

/// Initializes a new sidecar run. State stays in `workspace_dir`; artifacts may live elsewhere.
#[allow(clippy::too_many_arguments)]
pub fn start_workflow_run(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    slug: &str,
    task: &str,
    artifact_dir: Option<&Path>,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    validate_safe_slug(slug)?;
    def.validate()?;
    let workspace = canonical_existing_dir(workspace_dir, "状态工作区")?;
    let run_dir = secure_flow_run_dir(&workspace, slug, true)?;
    let _guard = acquire_exclusive_file_lock(&secure_flow_lock_path(&run_dir)?)?;
    ensure_git_info_exclude_preen(&workspace);

    let state_path = run_dir.join("state.json");
    if let Ok(meta) = fs::symlink_metadata(&state_path)
        && (is_link_or_junction(&meta) || !meta.is_file())
    {
        bail!("状态文件不是受控普通文件：{}", state_path.display());
    }
    let artifact_root = artifact_dir
        .map(|path| {
            let joined = if path.is_absolute() {
                path.to_path_buf()
            } else {
                workspace.join(path)
            };
            canonical_existing_dir(&joined, "产物根目录")
        })
        .transpose()?;
    if state_path.is_file()
        && let Some(root) = &artifact_root
        && root != &workspace
    {
        for stage in &def.stages {
            for raw_out in &stage.outputs {
                let rel = ensure_safe_workspace_rel_path(&render_safe_slug_vars(raw_out, slug))?;
                if secure_existing_artifact(root, &rel)?.is_some() {
                    bail!(
                        "重启实例 `{slug}` 检测到外部产物根目录中的旧输出 `{}`；请使用新 slug 或由宿主显式清理",
                        rel.display()
                    );
                }
            }
        }
    }

    // Delete only entries inside the verified run directory; entry links are unlinked, never followed.
    for entry in fs::read_dir(&run_dir).context("读取运行目录失败")? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name != ".state.lock" && name != "state.json" {
            remove_entry_no_follow(&entry.path())?;
        }
    }

    let now = Utc::now();
    let first_stage_id = def.stages.first().map(|stage| stage.id.clone());
    let visit_counts = first_stage_id
        .as_ref()
        .map(|id| BTreeMap::from([(id.clone(), 1)]))
        .unwrap_or_default();
    let state = FlowRunState {
        definition_hash: Some(def.definition_hash()),
        workflow_id: def.id.clone(),
        slug: slug.to_string(),
        task: task.trim().to_string(),
        state_root: workspace.clone(),
        artifact_root,
        current_stage_index: 0,
        current_stage_id: first_stage_id,
        status: FlowRunStatus::Running,
        retry_counts: BTreeMap::new(),
        visit_counts,
        stage_prompts: BTreeMap::new(),
        checks_skipped_stages: BTreeSet::new(),
        legacy_worktree_fallback: false,
        locked_artifact_hashes: BTreeMap::new(),
        started_at: now,
        updated_at: now,
        last_gate_error: None,
    };
    save_flow_run_state_unlocked(&workspace, slug, &state)?;
    let mut dispatch = build_stage_dispatch(
        &workspace, def, &state, providers, models, routing, quota, inventory,
    )?;
    let mut state = state;
    if maybe_render_stage_prompt(&workspace, def, &mut state, &mut dispatch)? {
        save_flow_run_state_unlocked(&workspace, slug, &state)?;
    }
    Ok(dispatch)
}

fn resolve_artifact_dir(state_root: &Path, artifact_dir: &Path) -> Result<PathBuf> {
    let joined = if artifact_dir.is_absolute() {
        artifact_dir.to_path_buf()
    } else {
        state_root.join(artifact_dir)
    };
    canonical_existing_dir(&joined, "产物根目录")
}

fn active_managed_worktree_dir(state_root: &Path, slug: &str) -> Result<Option<PathBuf>> {
    let workspace = canonical_existing_dir(state_root, "状态工作区")?;
    let mut current = workspace.clone();
    for component in [".preen", "worktrees", slug] {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_or_junction(&meta) || !meta.is_dir() {
                    bail!(
                        "旧 worktree 父链包含符号链接或非目录：{}",
                        current.display()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("读取旧 worktree 父链失败"),
        }
        let canonical = fs::canonicalize(&current).context("解析旧 worktree 失败")?;
        if !canonical.starts_with(&workspace) {
            bail!("旧 worktree 越出状态工作区：{}", current.display());
        }
        current = canonical;
    }
    if current.join(".git").exists() {
        Ok(Some(current))
    } else {
        Ok(None)
    }
}

pub fn effective_artifact_root(state: &FlowRunState) -> Result<PathBuf> {
    if let Some(root) = &state.artifact_root {
        return canonical_existing_dir(root, "产物根目录");
    }
    if state.legacy_worktree_fallback
        && let Some(path) = active_managed_worktree_dir(&state.state_root, &state.slug)?
    {
        return Ok(path);
    }
    canonical_existing_dir(&state.state_root, "状态工作区")
}

fn apply_artifact_dir(
    state: &mut FlowRunState,
    def: &WorkflowDefinition,
    artifact_dir: Option<&Path>,
) -> Result<()> {
    if let Some(dir) = artifact_dir {
        let new_root = resolve_artifact_dir(&state.state_root, dir)?;
        let current_root = effective_artifact_root(state)?;
        if new_root != current_root {
            let pending_outputs: BTreeSet<String> = def
                .stages
                .iter()
                .skip(resolve_state_stage_index(def, state))
                .flat_map(|stage| &stage.outputs)
                .map(|output| render_safe_slug_vars(output, &state.slug))
                .collect();
            for stage in &def.stages {
                for raw_out in &stage.outputs {
                    let rel = render_safe_slug_vars(raw_out, &state.slug);
                    let rel_path = ensure_safe_workspace_rel_path(&rel)?;
                    if let Some(path) = secure_existing_artifact(&new_root, &rel_path)? {
                        let actual_hash = compute_file_sha256_hex(&path)
                            .context("读取待绑定根目录的产物哈希失败")?;
                        if let Some(locked_hash) = state.locked_artifact_hashes.get(&rel)
                            && !pending_outputs.contains(&rel)
                        {
                            if &actual_hash != locked_hash {
                                bail!(
                                    "拒绝绑定 artifact_root：上游锁定产物 `{rel}` 的 SHA-256 不匹配"
                                );
                            }
                            continue;
                        }
                        bail!(
                            "拒绝绑定包含当前或未来阶段既有输出的 artifact_root；请在 start 时显式指定或使用空目录：`{rel}`"
                        );
                    }
                }
            }
        }
        state.artifact_root = Some(new_root);
        state.legacy_worktree_fallback = false;
    }
    Ok(())
}

pub fn load_flow_run_state(workspace_dir: &Path, slug: &str) -> Result<FlowRunState> {
    let workspace = canonical_existing_dir(workspace_dir, "状态工作区")?;
    let run_dir = secure_flow_run_dir(&workspace, slug, false)?;
    let path = run_dir.join("state.json");
    let meta = fs::symlink_metadata(&path).context("读取状态文件元数据失败")?;
    if is_link_or_junction(&meta) || !meta.is_file() {
        bail!("状态文件不是受控普通文件：{}", path.display());
    }
    let canonical = fs::canonicalize(&path).context("解析状态文件失败")?;
    if !canonical.starts_with(&run_dir) {
        bail!("状态文件越出运行目录：{}", path.display());
    }
    let raw = fs::read_to_string(&canonical)
        .with_context(|| format!("未找到工作流运行实例 `{slug}`（{}）", canonical.display()))?;
    let raw_value = serde_json::from_str::<serde_json::Value>(&raw).ok();
    let legacy_awaiting = raw_value
        .as_ref()
        .and_then(|value| value.get("status"))
        .and_then(|value| value.as_str())
        == Some("awaiting_approval");
    let legacy_unpinned = raw_value
        .as_ref()
        .and_then(|value| value.get("state_root"))
        .is_none_or(|value| value.is_null() || value.as_str().is_some_and(str::is_empty));
    let mut state: FlowRunState = serde_json::from_str(&raw)
        .with_context(|| format!("解析运行状态失败：{}", canonical.display()))?;
    if legacy_awaiting {
        state.last_gate_error = None;
    }
    if state.slug != slug {
        bail!("状态文件 slug 与请求不匹配：`{}` != `{slug}`", state.slug);
    }
    state.state_root = workspace.clone();
    state.artifact_root = state
        .artifact_root
        .as_deref()
        .map(|root| resolve_artifact_dir(&workspace, root))
        .transpose()?;
    state.legacy_worktree_fallback =
        (legacy_unpinned || state.legacy_worktree_fallback) && state.artifact_root.is_none();
    Ok(state)
}

fn save_flow_run_state_unlocked(
    workspace_dir: &Path,
    slug: &str,
    state: &FlowRunState,
) -> Result<()> {
    validate_safe_slug(slug)?;
    if state.slug != slug {
        bail!("拒绝写入不匹配的序列化 slug `{}`", state.slug);
    }
    let workspace = canonical_existing_dir(workspace_dir, "状态工作区")?;
    if state.state_root != workspace {
        bail!("状态根目录与加锁工作区不一致");
    }
    let run_dir = secure_flow_run_dir(&workspace, slug, false)?;
    let path = run_dir.join("state.json");
    if let Ok(meta) = fs::symlink_metadata(&path)
        && (is_link_or_junction(&meta) || !meta.is_file())
    {
        bail!("状态写入目标是符号链接或非普通文件：{}", path.display());
    }
    let mut json = serde_json::to_string_pretty(state)?;
    json.push('\n');
    atomic_write_str(&path, &json)
}

pub fn save_flow_run_state(workspace_dir: &Path, state: &FlowRunState) -> Result<()> {
    let slug = state.slug.clone();
    let run_dir = secure_flow_run_dir(workspace_dir, &slug, false)?;
    let _guard = acquire_exclusive_file_lock(&secure_flow_lock_path(&run_dir)?)?;
    save_flow_run_state_unlocked(workspace_dir, &slug, state)
}

fn current_visit(state: &FlowRunState, stage_id: &str) -> u32 {
    state.visit_counts.get(stage_id).copied().unwrap_or(0)
}

fn enter_stage(state: &mut FlowRunState, stage_id: &str) -> Result<u32> {
    let count = state
        .visit_counts
        .get(stage_id)
        .copied()
        .unwrap_or(0)
        .checked_add(1)
        .context("阶段 visit_count 溢出，拒绝继续")?;
    state.visit_counts.insert(stage_id.to_string(), count);
    state.stage_prompts.remove(stage_id);
    Ok(count)
}

fn input_hashes(stage: &WorkflowStage, state: &FlowRunState) -> Result<BTreeMap<String, String>> {
    let root = effective_artifact_root(state)?;
    let mut hashes = BTreeMap::new();
    for raw_in in &stage.inputs {
        let rel = render_safe_slug_vars(raw_in, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let path = secure_nonempty_artifact(&root, &rel_path)?;
        let hash = compute_file_sha256_hex(&path).context("读取输入哈希失败")?;
        hashes.insert(rel, hash);
    }
    Ok(hashes)
}

fn stage_output_hashes(
    stage: &WorkflowStage,
    state: &FlowRunState,
) -> Result<BTreeMap<String, String>> {
    let root = effective_artifact_root(state)?;
    let mut hashes = BTreeMap::new();
    for raw_out in &stage.outputs {
        let rel = render_safe_slug_vars(raw_out, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let path = secure_nonempty_artifact(&root, &rel_path).map_err(|error| {
            error.context(format!(
                "阶段 `{}` 必需产物缺失、为空或路径不安全",
                stage.id
            ))
        })?;
        let hash = compute_file_sha256_hex(&path)
            .with_context(|| format!("读取阶段 `{}` 产物失败：`{rel}`", stage.id))?;
        hashes.insert(rel, hash);
    }
    Ok(hashes)
}

fn missing_inputs(state: &FlowRunState, stage: &WorkflowStage) -> Result<Vec<String>> {
    let root = effective_artifact_root(state)?;
    let mut missing = Vec::new();
    for raw_in in &stage.inputs {
        let rel = render_safe_slug_vars(raw_in, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        if secure_existing_artifact(&root, &rel_path)?
            .is_none_or(|path| !fs::metadata(path).is_ok_and(|meta| meta.len() > 0))
        {
            missing.push(rel);
        }
    }
    Ok(missing)
}

fn render_stage_prompt_content(
    def: &WorkflowDefinition,
    state: &FlowRunState,
    stage: &WorkflowStage,
) -> Result<String> {
    let artifact_root = effective_artifact_root(state)?;
    let inputs = stage
        .inputs
        .iter()
        .map(|input| render_safe_slug_vars(input, &state.slug))
        .collect::<Vec<_>>();
    let outputs = stage
        .outputs
        .iter()
        .map(|output| render_safe_slug_vars(output, &state.slug))
        .collect::<Vec<_>>();
    Ok(format!(
        "# Preen Workflow `{}` · Stage `{}` ({})\n\nArtifact root: `{}`\nRequired inputs: {}\nExpected outputs: {}\n\n## Instruction\n\n{}\n",
        def.id,
        stage.id,
        stage.title,
        artifact_root.display(),
        if inputs.is_empty() {
            "none".into()
        } else {
            inputs.join(", ")
        },
        if outputs.is_empty() {
            "none".into()
        } else {
            outputs.join(", ")
        },
        render_instruction_vars(&stage.instruction, &state.slug, &state.task)
    ))
}

/// Writes a fresh delegated-stage prompt while the caller holds `.state.lock`.
fn render_stage_prompt_file(
    workspace_dir: &Path,
    slug: &str,
    def: &WorkflowDefinition,
    state: &mut FlowRunState,
    dispatch: &FlowStepDispatch,
) -> Result<PathBuf> {
    if state.status == FlowRunStatus::Completed
        || dispatch.execution_mode != "external-dispatch"
        || dispatch.stage_kind == WorkflowStageKind::Interactive
        || dispatch.slug != slug
    {
        bail!("当前阶段不是可生成提示词的进行中委派阶段");
    }
    let stage = def
        .stages
        .get(dispatch.stage_index)
        .with_context(|| format!("工作流 `{}` 阶段索引越界", def.id))?;
    let input_hashes = input_hashes(stage, state).map_err(|error| {
        error.context(format!(
            "无法生成阶段 `{}` 提示词：前置输入不存在、为空或路径不安全",
            stage.id
        ))
    })?;
    let workspace = canonical_existing_dir(workspace_dir, "状态工作区")?;
    let run_dir = secure_flow_run_dir(&workspace, slug, false)?;
    let file_name = format!("prompt-{}.md", stage.id);
    let rel = PathBuf::from(".preen")
        .join("flow")
        .join(slug)
        .join(&file_name);
    let prompt_path = run_dir.join(&file_name);
    if let Some(meta) = fs::symlink_metadata(&prompt_path).ok()
        && (is_link_or_junction(&meta) || !meta.is_file())
    {
        bail!("提示词路径不是受控普通文件：{}", prompt_path.display());
    }
    let artifact_root = effective_artifact_root(state)?;
    let content = render_stage_prompt_content(def, state, stage)?;
    let content_hash = sha256_hex(&content);
    let visit_count = current_visit(state, &stage.id);
    if let Some(existing) = secure_existing_artifact(&workspace, &rel)? {
        let same_visit = state
            .stage_prompts
            .get(&stage.id)
            .is_some_and(|record| record.visit_count == visit_count);
        let existing_hash = compute_file_sha256_hex(&existing).context("读取旧提示词失败")?;
        if same_visit && existing_hash == content_hash {
            state.stage_prompts.insert(
                stage.id.clone(),
                StagePromptRecord {
                    stage_id: stage.id.clone(),
                    visit_count,
                    artifact_root,
                    input_hashes,
                    content_hash,
                },
            );
            return Ok(prompt_path);
        }
        let generation = visit_count.saturating_sub(1).max(1);
        archive_artifact(&workspace, &rel, generation)?;
    }
    atomic_write_str(&prompt_path, &content)?;
    state.stage_prompts.insert(
        stage.id.clone(),
        StagePromptRecord {
            stage_id: stage.id.clone(),
            visit_count: current_visit(state, &stage.id),
            artifact_root,
            input_hashes,
            content_hash: sha256_hex(&content),
        },
    );
    Ok(prompt_path)
}

fn maybe_render_stage_prompt(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    state: &mut FlowRunState,
    dispatch: &mut FlowStepDispatch,
) -> Result<bool> {
    if state.status == FlowRunStatus::Completed || dispatch.execution_mode != "external-dispatch" {
        dispatch.prompt_file = None;
        return Ok(false);
    }
    let stage = &def.stages[dispatch.stage_index];
    let missing = missing_inputs(state, stage)?;
    if !missing.is_empty() {
        if dispatch.status_reason.is_none() {
            dispatch.status_reason = Some(format!(
                "前置输入未就绪，暂未生成提示词：`{}`",
                missing.join("`, `")
            ));
        }
        dispatch.prompt_file = None;
        state.stage_prompts.remove(&stage.id);
        return Ok(true);
    }
    dispatch.prompt_file = Some(render_stage_prompt_file(
        workspace_dir,
        &state.slug.clone(),
        def,
        state,
        dispatch,
    )?);
    Ok(true)
}

fn fresh_prompt_file(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    state: &FlowRunState,
    stage: &WorkflowStage,
    execution_mode: &str,
) -> Option<PathBuf> {
    if state.status == FlowRunStatus::Completed
        || execution_mode != "external-dispatch"
        || stage.kind == WorkflowStageKind::Interactive
    {
        return None;
    }
    let record = state.stage_prompts.get(&stage.id)?;
    let root = effective_artifact_root(state).ok()?;
    if record.visit_count != current_visit(state, &stage.id)
        || record.artifact_root != root
        || input_hashes(stage, state).ok()? != record.input_hashes
        || render_stage_prompt_content(def, state, stage)
            .is_ok_and(|content| sha256_hex(&content) != record.content_hash)
    {
        return None;
    }
    let workspace = workspace_dir.canonicalize().ok()?;
    let rel = PathBuf::from(".preen")
        .join("flow")
        .join(&state.slug)
        .join(format!("prompt-{}.md", stage.id));
    let path = secure_existing_artifact(&workspace, &rel).ok()??;
    let content = fs::read_to_string(&path).ok()?;
    (sha256_hex(&content) == record.content_hash).then_some(path)
}

#[allow(clippy::too_many_arguments)]
/// Pure read-only status/prompt query. An `artifact_dir` override is never persisted.
pub fn inspect_flow_run(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    slug: &str,
    artifact_dir: Option<&Path>,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    let mut state = load_flow_run_state(workspace_dir, slug)?;
    check_run_definition(&state, def)?;
    apply_artifact_dir(&mut state, def, artifact_dir)?;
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
/// Full locked read-modify-write cycle for explicit prompt generation and root overrides.
pub fn write_flow_stage_prompt(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    slug: &str,
    artifact_dir: Option<&Path>,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    let workspace = canonical_existing_dir(workspace_dir, "状态工作区")?;
    let run_dir = secure_flow_run_dir(&workspace, slug, false)?;
    let _guard = acquire_exclusive_file_lock(&secure_flow_lock_path(&run_dir)?)?;
    let mut state = load_flow_run_state(&workspace, slug)?;
    check_run_definition(&state, def)?;
    apply_artifact_dir(&mut state, def, artifact_dir)?;
    let mut dispatch = build_stage_dispatch(
        &workspace, def, &state, providers, models, routing, quota, inventory,
    )?;
    dispatch.prompt_file = Some(render_stage_prompt_file(
        &workspace, slug, def, &mut state, &dispatch,
    )?);
    state.updated_at = Utc::now();
    save_flow_run_state_unlocked(&workspace, slug, &state)?;
    Ok(dispatch)
}

/// Verifies deterministic gates and advances without spawning any AI subprocess.
#[allow(clippy::too_many_arguments)]
pub fn advance_workflow_run(
    paths: &PreenPaths,
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    slug: &str,
    artifact_dir: Option<&Path>,
    skip_checks: bool,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    validate_safe_slug(slug)?;
    def.validate()?;
    let workspace = canonical_existing_dir(workspace_dir, "状态工作区")?;
    let run_dir = secure_flow_run_dir(&workspace, slug, false)?;
    let _guard = acquire_exclusive_file_lock(&secure_flow_lock_path(&run_dir)?)?;
    let mut state = load_flow_run_state(&workspace, slug)?;
    check_run_definition(&state, def)?;
    apply_artifact_dir(&mut state, def, artifact_dir)?;
    let workspace_dir = workspace.as_path();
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
        save_flow_run_state_unlocked(workspace_dir, slug, &state)?;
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
    let artifact_root = effective_artifact_root(&state)?;
    let root_canon = canonical_existing_dir(&artifact_root, "产物根目录")?;

    let cur_rendered_outputs: BTreeSet<String> = cur_stage
        .outputs
        .iter()
        .map(|out| render_safe_slug_vars(out, &state.slug))
        .collect();
    for raw_in in &cur_stage.inputs {
        let rel = render_safe_slug_vars(raw_in, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let full = match secure_nonempty_artifact(&artifact_root, &rel_path) {
            Ok(path) => path,
            Err(error) => {
                let msg = format!(
                    "阶段 `{}` 前置输入缺失或路径不安全 `{rel}`：{error:#}",
                    cur_stage.id
                );
                return blocked_dispatch(
                    workspace_dir,
                    def,
                    &mut state,
                    msg,
                    providers,
                    models,
                    routing,
                    quota,
                    inventory,
                );
            }
        };
        let _ = full;
    }
    for (locked_rel, locked_hash) in &state.locked_artifact_hashes {
        if cur_rendered_outputs.contains(locked_rel) {
            continue;
        }
        let rel_path = ensure_safe_workspace_rel_path(locked_rel)?;
        let actual_hash = secure_existing_artifact(&artifact_root, &rel_path)?
            .and_then(|path| compute_file_sha256_hex(&path));
        if actual_hash.as_deref() != Some(locked_hash.as_str()) {
            let msg = format!(
                "安全门禁拦截：检测到上游锁定契约产物 `{locked_rel}` 被删改（严禁在下游阶段删除或篡改设计规格/测试门禁脚本）"
            );
            return blocked_dispatch(
                workspace_dir,
                def,
                &mut state,
                msg,
                providers,
                models,
                routing,
                quota,
                inventory,
            );
        }
    }

    for raw_out in &cur_stage.outputs {
        let rel = render_safe_slug_vars(raw_out, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let full = match secure_nonempty_artifact(&artifact_root, &rel_path) {
            Ok(path) => path,
            Err(error) => {
                let msg = format!(
                    "阶段 `{}` 门禁拦截：产物不存在、为空或路径不安全 `{rel}`：{error:#}",
                    cur_stage.id
                );
                return blocked_dispatch(
                    workspace_dir,
                    def,
                    &mut state,
                    msg,
                    providers,
                    models,
                    routing,
                    quota,
                    inventory,
                );
            }
        };
        let canonical = fs::canonicalize(&full).context("解析输出产物失败")?;
        if !canonical.starts_with(&root_canon) {
            bail!("输出产物越出 artifact_root：{}", canonical.display());
        }
    }

    if skip_checks && cur_stage.check_command.is_some() {
        state.checks_skipped_stages.insert(cur_stage.id.clone());
    }
    let pre_check_output_hashes = stage_output_hashes(cur_stage, &state)?;
    if !skip_checks && let Some(check_cmd) = &cur_stage.check_command {
        if check_cmd.contains("{{task}}") {
            bail!(
                "阶段 `{}` 的 `check_command` 禁止直接拼接 `{{{{task}}}}`（请使用环境变量 `$PREEN_FLOW_TASK`）",
                cur_stage.id
            );
        }
        let rendered_cmd = render_safe_slug_vars(check_cmd, &state.slug);
        let (passed, combined_out) = run_gate_shell_command(
            paths,
            &artifact_root,
            &rendered_cmd,
            &state.slug,
            &state.task,
        )?;
        let post_check_output_hashes = stage_output_hashes(cur_stage, &state).map_err(|error| {
            error.context("check_command 结束后产物复验失败；检查命令必须被视为可信本地代码")
        })?;
        if post_check_output_hashes != pre_check_output_hashes {
            let msg = format!(
                "阶段 `{}` 的 check_command 删除或修改了已验收输出，拒绝通过",
                cur_stage.id
            );
            return blocked_dispatch(
                workspace_dir,
                def,
                &mut state,
                msg,
                providers,
                models,
                routing,
                quota,
                inventory,
            );
        }
        for (locked_rel, locked_hash) in &state.locked_artifact_hashes {
            if cur_rendered_outputs.contains(locked_rel) {
                continue;
            }
            let rel_path = ensure_safe_workspace_rel_path(locked_rel)?;
            let actual_hash = secure_existing_artifact(&artifact_root, &rel_path)?
                .and_then(|path| compute_file_sha256_hex(&path));
            if actual_hash.as_deref() != Some(locked_hash.as_str()) {
                let msg =
                    format!("check_command 后安全复验失败：上游锁定契约产物 `{locked_rel}` 被删改");
                return blocked_dispatch(
                    workspace_dir,
                    def,
                    &mut state,
                    msg,
                    providers,
                    models,
                    routing,
                    quota,
                    inventory,
                );
            }
        }
        if !passed {
            let cur_try = state
                .retry_counts
                .get(&cur_stage.id)
                .copied()
                .unwrap_or(0)
                .checked_add(1)
                .context("阶段 retry_count 溢出，拒绝继续")?;
            state.retry_counts.insert(cur_stage.id.clone(), cur_try);
            if let Some(rollback_id) = &cur_stage.on_fail_goto
                && cur_try <= u32::from(cur_stage.max_retries)
                && let Some(target_idx) = def.stages.iter().position(|s| &s.id == rollback_id)
            {
                let lo = target_idx.min(cur_idx);
                let hi = target_idx.max(cur_idx);
                for stage in &def.stages[lo..=hi] {
                    for raw_out in &stage.outputs {
                        let rel = render_safe_slug_vars(raw_out, &state.slug);
                        state.locked_artifact_hashes.remove(&rel);
                        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
                        if secure_existing_artifact(&artifact_root, &rel_path)?.is_some() {
                            archive_artifact(&artifact_root, &rel_path, cur_try)?;
                        }
                    }
                }
                let msg = format!(
                    "测试门禁 `{rendered_cmd}` 未通过（第 {cur_try}/{} 次），旧产物已归档为 `.attempt-{cur_try}`，已自动打回阶段 `{rollback_id}` 修复：{}",
                    cur_stage.max_retries,
                    truncate_tail(&combined_out, 320)
                );
                state.current_stage_index = target_idx;
                state.current_stage_id = Some(rollback_id.clone());
                enter_stage(&mut state, rollback_id)?;
                state.status = FlowRunStatus::Running;
                state.last_gate_error = Some(msg.clone());
                state.updated_at = Utc::now();
                save_flow_run_state_unlocked(workspace_dir, slug, &state)?;
                let mut dispatch = build_stage_dispatch(
                    workspace_dir,
                    def,
                    &state,
                    providers,
                    models,
                    routing,
                    quota,
                    inventory,
                )?;
                dispatch.status_reason = Some(msg);
                if maybe_render_stage_prompt(workspace_dir, def, &mut state, &mut dispatch)? {
                    save_flow_run_state_unlocked(workspace_dir, slug, &state)?;
                }
                return Ok(dispatch);
            }
            let msg = format!(
                "阶段 `{}` 验证命令 `{rendered_cmd}` 失败（已达最大重试次数 {}）：{}",
                cur_stage.id,
                cur_stage.max_retries,
                truncate_tail(&combined_out, 320)
            );
            return blocked_dispatch(
                workspace_dir,
                def,
                &mut state,
                msg,
                providers,
                models,
                routing,
                quota,
                inventory,
            );
        }
    }

    for raw_out in &cur_stage.outputs {
        let rel = render_safe_slug_vars(raw_out, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        let full = secure_nonempty_artifact(&artifact_root, &rel_path)?;
        let hash = compute_file_sha256_hex(&full).context("计算输出锁哈希失败")?;
        state.locked_artifact_hashes.insert(rel, hash);
    }

    let mut matched_target_idx = None;
    for transition in &cur_stage.transitions {
        let rel = render_safe_slug_vars(&transition.match_file, &state.slug);
        let rel_path = ensure_safe_workspace_rel_path(&rel)?;
        if let Some(path) = secure_existing_artifact(&artifact_root, &rel_path)?
            && let Ok(content) = fs::read_to_string(path)
            && matches_transition_pattern(&content, &transition.match_pattern)
        {
            matched_target_idx = def.stages.iter().position(|s| s.id == transition.goto);
            if matched_target_idx.is_some() {
                break;
            }
        }
    }
    if matched_target_idx.is_none()
        && let Some(next_id) = &cur_stage.next_stage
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
        state.current_stage_index = cur_idx + 1;
        state.current_stage_id = Some(def.stages[cur_idx + 1].id.clone());
        state.status = FlowRunStatus::Running;
    }
    if state.status == FlowRunStatus::Running {
        let next_id = state.current_stage_id.clone().context("下一阶段缺少 ID")?;
        enter_stage(&mut state, &next_id)?;
    }
    state.last_gate_error = None;
    state.updated_at = Utc::now();
    save_flow_run_state_unlocked(workspace_dir, slug, &state)?;
    let mut dispatch = build_stage_dispatch(
        workspace_dir,
        def,
        &state,
        providers,
        models,
        routing,
        quota,
        inventory,
    )?;
    if maybe_render_stage_prompt(workspace_dir, def, &mut state, &mut dispatch)? {
        save_flow_run_state_unlocked(workspace_dir, slug, &state)?;
    }
    Ok(dispatch)
}

#[allow(clippy::too_many_arguments)]
fn blocked_dispatch(
    workspace_dir: &Path,
    def: &WorkflowDefinition,
    state: &mut FlowRunState,
    msg: String,
    providers: &BTreeMap<String, ProviderConfig>,
    models: &BTreeMap<String, ModelConfig>,
    routing: &RoutingPolicyConfig,
    quota: &QuotaLedger,
    inventory: &AgentInventorySnapshot,
) -> Result<FlowStepDispatch> {
    state.status = FlowRunStatus::BlockedGate;
    state.last_gate_error = Some(msg.clone());
    state.updated_at = Utc::now();
    let slug = state.slug.clone();
    save_flow_run_state_unlocked(workspace_dir, &slug, state)?;
    let mut dispatch = build_stage_dispatch(
        workspace_dir,
        def,
        state,
        providers,
        models,
        routing,
        quota,
        inventory,
    )?;
    dispatch.status_reason = Some(msg.clone());
    dispatch.blocker = Some(msg);
    Ok(dispatch)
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
    let required_inputs = stage
        .inputs
        .iter()
        .map(|s| render_safe_slug_vars(s, &state.slug))
        .collect();
    let expected_outputs = stage
        .outputs
        .iter()
        .map(|s| render_safe_slug_vars(s, &state.slug))
        .collect();

    let mut route_error = None;
    let resolved_route = if state.status == FlowRunStatus::Completed
        || stage.kind == WorkflowStageKind::Interactive
    {
        None
    } else if let Some(pinned) = stage.pinned_agent {
        let now = Utc::now();
        let pinned_model = stage.pinned_model.as_deref();
        let own_provider = pinned_model
            .and_then(|model| models.get(model))
            .map(|model| model.provider.as_str());
        let cooled = pinned_model.is_some_and(|model| {
            quota
                .models
                .get(model)
                .is_some_and(|entry| entry.is_on_cooldown(now))
        }) || own_provider.is_some_and(|provider_id| {
            quota.providers.get(provider_id).is_some_and(|entry| {
                entry.is_on_cooldown(now)
                    || entry.level == crate::core::provider_quota::QuotaHealthLevel::Exhausted
            })
        });
        Some(ResolvedRoute {
            role: stage.role.clone().unwrap_or_else(|| "pinned".into()),
            agent: pinned,
            binary_path: inventory
                .get(pinned)
                .and_then(|item| item.primary_binary())
                .map(|binary| binary.path.clone()),
            provider: own_provider.map(ToOwned::to_owned),
            model: stage.pinned_model.clone(),
            effective_score: 999,
            fallback_used: false,
            cooled,
            reason: "阶段显式固定 Agent".into(),
            skipped_candidates: Vec::new(),
            launch_args: routing.agent_args.get(&pinned).cloned().unwrap_or_default(),
        })
    } else if let Some(role_name) = &stage.role {
        match resolve_role_route(
            role_name,
            providers,
            models,
            routing,
            quota,
            inventory,
            Utc::now(),
        ) {
            Ok(route) => Some(route),
            Err(error) => {
                route_error = Some(error.to_string());
                None
            }
        }
    } else {
        None
    };

    let execution_mode = if state.status == FlowRunStatus::Completed {
        "completed"
    } else if stage.kind == WorkflowStageKind::Interactive {
        "host-interactive"
    } else if stage.role.is_some() || stage.pinned_agent.is_some() {
        "external-dispatch"
    } else {
        "host-interactive"
    };
    let status_reason = state.last_gate_error.clone();
    let blocker = if state.status == FlowRunStatus::BlockedGate {
        state
            .last_gate_error
            .clone()
            .or_else(|| route_error.clone())
    } else {
        route_error.clone()
    };
    Ok(FlowStepDispatch {
        definition_hash: state.definition_hash.clone(),
        execution_guidance: super::flow_compile::lite_execution_guidance(
            super::flow_compile::detect_mode_profile(def),
        )
        .trim_end(),
        workflow_id: def.id.clone(),
        slug: state.slug.clone(),
        status: state.status,
        stage_index: idx,
        total_stages,
        stage_id: stage.id.clone(),
        stage_title: stage.title.clone(),
        stage_kind: stage.kind,
        execution_mode,
        resolved_route,
        rendered_instruction,
        required_inputs,
        expected_outputs,
        worktree_isolation: stage.worktree_isolation,
        prompt_file: fresh_prompt_file(workspace_dir, def, state, stage, execution_mode),
        checks_skipped_stages: state.checks_skipped_stages.iter().cloned().collect(),
        check_command_preview: stage
            .check_command
            .as_deref()
            .map(|cmd| render_safe_slug_vars(cmd, &state.slug)),
        status_reason,
        route_error,
        blocker,
    })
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

/// Compiles a Preen workflow into a sidecar-protocol trigger for `agent`.
/// All targets delegate execution to their host and call only Preen control-plane commands.
pub const fn workflow_target_format_label(agent: AgentId) -> &'static str {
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
        AgentId::KimiCli => "Kimi Code CLI Skill (SKILL.md)",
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
    backup_check_only: bool,
) -> Result<CompiledWorkflowArtifact> {
    let _ = backup_check_only;
    let home = &paths.home_dir;
    let trigger_slug = format!("flow-{}", def.id);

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
                content: render_slash_markdown_command(def, "<task>"),
            })
        }
        AgentId::Omp => {
            let target = crate::adapters::omp::OmpAdapter::agent_dir(paths)
                .join("prompts")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "OMP Prompt Template (.md)",
                content: crate::core::flow_compile::render_full_legacy_adapter(
                    def,
                    agent,
                    &trigger_slug,
                ),
            })
        }
        AgentId::Pi => {
            let target = crate::adapters::pi::PiAdapter::agent_dir(paths)
                .join("prompts")
                .join(format!("{trigger_slug}.md"));
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Pi Prompt Template (.md)",
                content: render_slash_markdown_command(def, "<task>"),
            })
        }
        AgentId::Windsurf => {
            let target = home
                .join(".codeium")
                .join("windsurf")
                .join("global_workflows")
                .join(format!("{trigger_slug}.md"));
            let content = render_slash_markdown_command(def, "<user-task>");
            let char_count = content.chars().count();
            if char_count > 12_000 {
                bail!(
                    "Windsurf 全局工作流超过 12000 字符上限（当前 {char_count} 字符），请精简阶段说明"
                );
            }
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: "Windsurf Global Workflow (.md)",
                content,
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
        | AgentId::KimiCli
        | AgentId::VsCodeCopilot
        | AgentId::Kiro => {
            let Some(skills_root) = adapter_for(agent).skills_dir(paths) else {
                bail!("客户端 `{}` 不支持本地工作流挂载", agent.display_name());
            };
            let target = skills_root.join(&trigger_slug).join("SKILL.md");
            Ok(CompiledWorkflowArtifact {
                target_path: target,
                format_label: workflow_target_format_label(agent),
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

pub(crate) fn expected_workflow_target_with_root(
    paths: &PreenPaths,
    workflow_id: &str,
    agent: AgentId,
) -> Result<(PathBuf, PathBuf)> {
    validate_safe_slug(workflow_id)?;
    let trigger = format!("flow-{workflow_id}");
    let home = &paths.home_dir;
    let (root, target) = match agent {
        AgentId::GeminiCli => {
            let root = home.join(".gemini").join("commands");
            (root.clone(), root.join(format!("{trigger}.toml")))
        }
        AgentId::OpenCode => {
            let root = paths.xdg_config_dir().join("opencode").join("commands");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::Omp => {
            let root = crate::adapters::omp::OmpAdapter::agent_dir(paths).join("prompts");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::Pi => {
            let root = crate::adapters::pi::PiAdapter::agent_dir(paths).join("prompts");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::Windsurf => {
            let root = home
                .join(".codeium")
                .join("windsurf")
                .join("global_workflows");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::Cline => {
            let root = home.join(".cline").join("workflows");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::RooCode => {
            let root = home.join(".roo").join("commands");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::Trae => {
            let root = home.join(".trae").join("commands");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::Cursor => {
            let root = home.join(".cursor").join("commands");
            (root.clone(), root.join(format!("{trigger}.md")))
        }
        AgentId::ClaudeCode
        | AgentId::Codex
        | AgentId::Antigravity
        | AgentId::KimiCli
        | AgentId::VsCodeCopilot
        | AgentId::Kiro => {
            let Some(root) = adapter_for(agent).skills_dir(paths) else {
                bail!("客户端 `{}` 不支持本地工作流挂载", agent.display_name());
            };
            (root.clone(), root.join(&trigger).join("SKILL.md"))
        }
        AgentId::ClaudeDesktop | AgentId::Zed => {
            bail!("客户端 `{}` 仅支持 MCP 服务", agent.display_name())
        }
    };
    Ok((root, target))
}

/// Pure target derivation for mounts and unmounts; never renders workflow content.
pub fn expected_workflow_target_path(
    paths: &PreenPaths,
    workflow_id: &str,
    agent: AgentId,
) -> Result<PathBuf> {
    expected_workflow_target_with_root(paths, workflow_id, agent).map(|(_, target)| target)
}

fn expected_workflow_artifact_paths(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    agent: AgentId,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut expected = vec![expected_workflow_target_with_root(paths, &def.id, agent)?];
    if agent == AgentId::ClaudeCode {
        let root = paths.home_dir.join(".claude").join("workflows");
        expected.push((root.clone(), root.join(format!("{}.js", def.id))));
    }
    if agent == AgentId::Kiro {
        let root = paths.home_dir.join(".kiro").join("workflows");
        expected.push((root.clone(), root.join(format!("{}.workflow.yaml", def.id))));
    }
    Ok(expected)
}

fn mount_check_base(paths: &PreenPaths, trusted_root: &Path, target: &Path) -> PathBuf {
    if target.starts_with(&paths.home_dir) {
        return paths.home_dir.clone();
    }
    let xdg = paths.xdg_config_dir();
    if target.starts_with(&xdg) {
        return xdg;
    }
    for agent_dir in [
        crate::adapters::omp::OmpAdapter::agent_dir(paths),
        crate::adapters::pi::PiAdapter::agent_dir(paths),
        crate::adapters::kimi_cli::KimiCliAdapter::kimi_home(paths),
    ] {
        if target.starts_with(&agent_dir)
            && let Some(parent) = agent_dir.parent()
        {
            return parent.to_path_buf();
        }
    }
    trusted_root.to_path_buf()
}

/// Walks components below `base`; returns Ok(false) when a component does not exist yet.
fn walk_no_follow_chain(base: &Path, target: &Path) -> Result<bool> {
    let relative = target
        .strip_prefix(base)
        .context("目标路径不在校验基准根目录内")?;
    let mut current = base.to_path_buf();
    let components: Vec<_> = relative.components().collect();
    for (idx, component) in components.iter().enumerate() {
        let Component::Normal(name) = component else {
            bail!("目标路径包含非法路径组件：{}", relative.display());
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if is_link_or_junction(&meta) {
                    bail!(
                        "目标父链包含符号链接或联接点，拒绝操作：{}",
                        current.display()
                    );
                }
                if idx + 1 < components.len() && !meta.is_dir() {
                    bail!("目标父组件不是目录：{}", current.display());
                }
                if idx + 1 == components.len() && !meta.is_file() {
                    bail!("目标不是普通文件：{}", current.display());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error).context("读取目标父链失败"),
        }
    }
    Ok(true)
}

fn ensure_no_link_meta(path: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link_or_junction(&meta) => {
            bail!("{label}不能是符号链接或联接点：{}", path.display());
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context(format!("读取{label}失败")),
    }
}

fn validate_mount_base_chain(base: &Path, target: &Path, home_dir: &Path) -> Result<bool> {
    // 自定义 XDG 或 OMP/PI 基准目录自身不得为链接；不检查 home_dir 上方系统目录以免 macOS /var 误伤。
    if base != home_dir {
        ensure_no_link_meta(base, "挂载校验基准目录")?;
    }
    walk_no_follow_chain(base, target)
}

pub(crate) fn validate_mount_destination_under_paths(
    paths: &PreenPaths,
    trusted_root: &Path,
    target: &Path,
) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(trusted_root)
        && (is_link_or_junction(&meta) || !meta.is_dir())
    {
        bail!("客户端挂载根目录不是受控目录：{}", trusted_root.display());
    }
    let base = mount_check_base(paths, trusted_root, target);
    let _ = validate_mount_base_chain(&base, target, &paths.home_dir)?;
    for agent_dir in [
        crate::adapters::omp::OmpAdapter::agent_dir(paths),
        crate::adapters::pi::PiAdapter::agent_dir(paths),
        crate::adapters::kimi_cli::KimiCliAdapter::kimi_home(paths),
    ] {
        if target.starts_with(&agent_dir) {
            ensure_no_link_meta(&agent_dir, "客户端代理目录")?;
        }
    }
    Ok(())
}

/// Walks every component from the trusted client root; no link is followed or canonicalized away.
pub(crate) fn validate_owned_workflow_artifact(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    agent: AgentId,
    record: &ManagedWorkflowRecord,
) -> Result<Option<PathBuf>> {
    let expected = expected_workflow_artifact_paths(paths, def, agent)?;
    let Some((trusted_root, expected_path)) = expected
        .iter()
        .find(|(_, path)| *path == record.artifact_path)
    else {
        bail!(
            "托管账本路径不符合客户端 `{agent}` 与工作流 `{}` 的预期目标：{}",
            def.id,
            record.artifact_path.display()
        );
    };
    let base = mount_check_base(paths, trusted_root, expected_path);
    if !validate_mount_base_chain(&base, expected_path, &paths.home_dir)? {
        return Ok(None);
    }
    for agent_dir in [
        crate::adapters::omp::OmpAdapter::agent_dir(paths),
        crate::adapters::pi::PiAdapter::agent_dir(paths),
        crate::adapters::kimi_cli::KimiCliAdapter::kimi_home(paths),
    ] {
        if expected_path.starts_with(&agent_dir) {
            ensure_no_link_meta(&agent_dir, "客户端代理目录")?;
        }
    }
    let root_meta = match fs::symlink_metadata(trusted_root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("读取客户端挂载根目录失败"),
    };
    if is_link_or_junction(&root_meta) || !root_meta.is_dir() {
        bail!("客户端挂载根目录不是受控目录：{}", trusted_root.display());
    }
    let current = expected_path.clone();
    let content = fs::read_to_string(&current).context("读取托管工作流内容失败")?;
    if sha256_hex(&content) != record.content_hash {
        bail!("托管工作流已被外部修改，拒绝删除：{}", current.display());
    }
    Ok(Some(current))
}

fn remove_owned_workflow_artifact(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    agent: AgentId,
    record: &ManagedWorkflowRecord,
) -> Result<()> {
    let Some(path) = validate_owned_workflow_artifact(paths, def, agent, record)? else {
        return Ok(());
    };
    fs::remove_file(&path).with_context(|| format!("移除托管工作流失败：{}", path.display()))?;
    if path.file_name().and_then(|name| name.to_str()) == Some("SKILL.md")
        && let Some(parent) = path.parent()
        && parent.file_name().and_then(|name| name.to_str())
            == Some(format!("flow-{}", def.id).as_str())
    {
        match fs::remove_dir(parent) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error).context("移除空工作流包装目录失败"),
        }
    }
    Ok(())
}

/// Compiles or removes a workflow trigger on `agent` non-destructively, recording ownership and
/// SHA-256 hash inside `managed_workflows`.
#[allow(clippy::too_many_arguments)]
pub fn set_workflow_agent_enabled(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    reg_entry: &mut WorkflowRegistryEntry,
    managed_workflows: &mut BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
    backup_retention: usize,
    agent: AgentId,
    enabled: bool,
) -> Result<Option<PathBuf>> {
    if enabled {
        let artifact = compile_workflow_for_agent(paths, def, agent, false)?;
        let previous = managed_workflows
            .get(&agent)
            .and_then(|records| records.get(&def.id))
            .cloned();
        if let Some(old) = &previous {
            validate_owned_workflow_artifact(paths, def, agent, old)?;
        }
        let (trusted_root, _) = expected_workflow_target_with_root(paths, &def.id, agent)?;
        validate_mount_destination_under_paths(paths, &trusted_root, &artifact.target_path)?;
        if artifact.target_path.exists()
            && previous
                .as_ref()
                .is_none_or(|old| old.artifact_path != artifact.target_path)
        {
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
        if let Some(old) = previous
            && old.artifact_path != artifact.target_path
        {
            remove_owned_workflow_artifact(paths, def, agent, &old)?;
        }
        let hash = sha256_hex(&artifact.content);
        managed_workflows.entry(agent).or_default().insert(
            def.id.clone(),
            ManagedWorkflowRecord {
                artifact_path: artifact.target_path.clone(),
                format: artifact.format_label.to_string(),
                content_hash: hash,
                updated_at: Utc::now(),
                compile_key: None,
                compile_mode: Some("full".to_string()),
                definition_hash: Some(def.definition_hash()),
            },
        );
        reg_entry.agents.insert(agent);
        Ok(Some(artifact.target_path))
    } else {
        let record = managed_workflows
            .get(&agent)
            .and_then(|records| records.get(&def.id))
            .cloned();
        if let Some(record) = record {
            remove_owned_workflow_artifact(paths, def, agent, &record)?;
            if let Some(agent_map) = managed_workflows.get_mut(&agent) {
                agent_map.remove(&def.id);
                if agent_map.is_empty() {
                    managed_workflows.remove(&agent);
                }
            }
        }
        reg_entry.agents.remove(&agent);
        Ok(None)
    }
}

pub(crate) fn sha256_hex(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}

pub(crate) fn escape_yaml_double_quoted(raw: &str) -> String {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    serde_json::to_string(&single_line)
        .unwrap_or_else(|_| format!("\"{}\"", single_line.replace('"', "'")))
}

pub(crate) fn render_stage_overview_markdown(def: &WorkflowDefinition) -> String {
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
    crate::core::flow_compile::render_full_legacy_adapter(def, agent, trigger_slug)
}

fn render_slash_markdown_command(def: &WorkflowDefinition, arg_token: &str) -> String {
    crate::core::flow_compile::render_legacy_slash_markdown(def, arg_token)
}

fn render_gemini_toml_command(def: &WorkflowDefinition) -> String {
    crate::core::flow_compile::render_full_legacy_adapter(
        def,
        AgentId::GeminiCli,
        &format!("flow-{}", def.id),
    )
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
                    worktree_isolation: false,
                    host_instruction: None,
                    worker_instruction: None,
                    summary: None,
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
                    worktree_isolation: false,
                    host_instruction: None,
                    worker_instruction: None,
                    summary: None,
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
                    worktree_isolation: false,
                    host_instruction: None,
                    worker_instruction: None,
                    summary: None,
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
                    worktree_isolation: true,
                    host_instruction: None,
                    worker_instruction: None,
                    summary: None,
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
                    worktree_isolation: false,
                    host_instruction: None,
                    worker_instruction: None,
                    summary: None,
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
                    worktree_isolation: false,
                    host_instruction: None,
                    worker_instruction: None,
                    summary: None,
                },
            ],
            host_protocol: None,
            offline_summary: None,
            offline_constraints: Vec::new(),
            offline_constraints_ref: None,
            compile_mode_hint: None,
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
                roles,
                agent_args: BTreeMap::new(),
            },
        )
    }

    #[test]
    fn workflow_state_machine_enforces_artifact_and_test_retry_loop() {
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
            None,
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
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d1.stage_id, "discuss");

        // Try advancing `discuss` BEFORE writing `01-requirements.md` -> BLOCKED!
        let blocked_out = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(blocked_out.status, FlowRunStatus::BlockedGate);
        assert_eq!(blocked_out.stage_id, "discuss");

        // Write `01-requirements.md` -> advances once to `spec_doc` (routed to `design` -> Antigravity!)
        let req_file = ws.join(".preen/flow/auth-api/01-requirements.md");
        atomic_write_str(&req_file, "# Confirmed Requirements\n").unwrap();
        let d2 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d2.stage_id, "spec_doc");
        assert_eq!(
            d2.resolved_route.as_ref().unwrap().agent,
            ManagedAgentId::Antigravity
        );

        // Complete `spec_doc` -> advances once to `implement` (routed to `code` -> Codex!)
        atomic_write_str(&ws.join("docs/specs/auth-api.md"), "# API Spec\n").unwrap();
        let d3 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d3.stage_id, "implement");
        assert_eq!(
            d3.resolved_route.as_ref().unwrap().agent,
            ManagedAgentId::Codex
        );

        // Advance `implement` -> `verify_tests`
        let d4 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d4.stage_id, "verify_tests");

        // Run `verify_tests` WITHOUT `tests_green.flag` -> automatically rolls back to `implement`!
        let rolled_back = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(rolled_back.stage_id, "implement");
        assert!(
            rolled_back
                .status_reason
                .as_deref()
                .unwrap()
                .contains("已自动打回")
        );

        // Fix test, advance `implement` -> `verify_tests` -> `deliver` (OMP Flash) -> Completed!
        atomic_write_str(&ws.join("tests_green.flag"), "ok").unwrap();
        let _ = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        let d5 = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(d5.stage_id, "deliver");
        assert_eq!(
            d5.resolved_route.as_ref().unwrap().agent,
            ManagedAgentId::Omp
        );

        atomic_write_str(&ws.join(".preen/flow/auth-api/05-delivery.md"), "# Done\n").unwrap();
        let done = advance_workflow_run(
            &paths, &ws, &wf, "auth-api", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(done.status, FlowRunStatus::Completed);
    }

    #[test]
    fn pinned_route_marks_active_model_cooldown() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let mut quota = QuotaLedger::default();
        quota
            .set_model_cooldown(
                "deepseek/deepseek-chat-flash",
                chrono::Duration::minutes(30),
                Some("429".into()),
                Utc::now(),
            )
            .unwrap();
        let mut wf = sample_spec_workflow();
        wf.stages[0].pinned_agent = Some(ManagedAgentId::Omp);
        wf.stages[0].pinned_model = Some("deepseek/deepseek-chat-flash".into());
        let dispatch = start_workflow_run(
            &ws,
            &wf,
            "cooled-pin",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &AgentInventorySnapshot::default(),
        )
        .unwrap();
        assert!(dispatch.resolved_route.unwrap().cooled);
    }

    #[test]
    fn flow_dispatch_launch_args_use_final_agent_for_role_and_pinned() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, mut routing) = sample_routing_config();
        routing
            .set_agent_args(ManagedAgentId::Omp, vec!["--omp-arg".into()])
            .unwrap();
        routing
            .set_agent_args(
                ManagedAgentId::Codex,
                vec!["--codex-arg".into(), "x y".into()],
            )
            .unwrap();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();

        let mut wf = sample_spec_workflow();
        wf.stages[0].role = Some("fast".into());
        wf.stages[0].pinned_agent = None;
        let role_dispatch = start_workflow_run(
            &ws,
            &wf,
            "role-args",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let role_route = role_dispatch.resolved_route.unwrap();
        assert_eq!(role_route.agent, ManagedAgentId::Omp);
        assert_eq!(role_route.launch_args, vec!["--omp-arg".to_string()]);

        wf.stages[0].pinned_agent = Some(ManagedAgentId::Codex);
        wf.stages[0].pinned_model = Some("gpt-6.3-astra".into());
        let pinned_dispatch = start_workflow_run(
            &ws,
            &wf,
            "pinned-args",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let pinned_route = pinned_dispatch.resolved_route.unwrap();
        assert_eq!(pinned_route.agent, ManagedAgentId::Codex);
        assert_eq!(
            pinned_route.launch_args,
            vec!["--codex-arg".to_string(), "x y".to_string()]
        );

        wf.stages[0].pinned_agent = Some(ManagedAgentId::ClaudeCode);
        wf.stages[0].pinned_model = None;
        let unset_dispatch = start_workflow_run(
            &ws,
            &wf,
            "pinned-unset-args",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(
            unset_dispatch
                .resolved_route
                .unwrap()
                .launch_args
                .is_empty()
        );
    }

    #[test]
    fn prompt_preflight_rejects_missing_inputs() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let wf = sample_spec_workflow();
        let _ = start_workflow_run(
            &ws,
            &wf,
            "missing-input",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let mut state = load_flow_run_state(&ws, "missing-input").unwrap();
        state.current_stage_index = 2;
        state.current_stage_id = Some("spec_doc".into());
        let dispatch = build_stage_dispatch(
            &ws, &wf, &state, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        let error =
            render_stage_prompt_file(&ws, "missing-input", &wf, &mut state, &dispatch).unwrap_err();
        assert!(format!("{error:#}").contains("前置输入不存在、为空或路径不安全"));
    }

    #[test]
    fn legacy_state_reads_legacy_worktree_without_creating_one() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("legacy", "Legacy", "Legacy", vec![]).unwrap();
        wf.stages[0].outputs = vec![".preen/flow/{{slug}}/out.md".into()];
        start_workflow_run(
            &ws, &wf, "old-run", "Test", None, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        let state_path = ws.join(".preen/flow/old-run/state.json");
        let mut legacy_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
        legacy_json["status"] = serde_json::json!("awaiting_approval");
        legacy_json["last_gate_error"] = serde_json::json!("旧审批阻塞");
        legacy_json["approved_stages"] = serde_json::json!(["id:step-1"]);
        legacy_json["stage_approvals"] = serde_json::json!({"step-1": {"stage_id": "step-1"}});
        legacy_json.as_object_mut().unwrap().remove("state_root");
        legacy_json.as_object_mut().unwrap().remove("artifact_root");
        atomic_write_str(&state_path, &legacy_json.to_string()).unwrap();
        let legacy_wt = ws.join(".preen/worktrees/old-run");
        fs::create_dir_all(legacy_wt.join(".git")).unwrap();
        atomic_write_str(
            &legacy_wt.join(".preen/flow/old-run/out.md"),
            "legacy output\n",
        )
        .unwrap();
        let before_read = fs::read(&state_path).unwrap();
        let loaded_legacy = load_flow_run_state(&ws, "old-run").unwrap();
        assert_eq!(loaded_legacy.status, FlowRunStatus::Running);
        assert!(loaded_legacy.last_gate_error.is_none());
        assert!(loaded_legacy.legacy_worktree_fallback);
        assert_eq!(
            effective_artifact_root(&loaded_legacy).unwrap(),
            fs::canonicalize(&legacy_wt).unwrap()
        );
        let inspected = inspect_flow_run(
            &ws, &wf, "old-run", None, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(inspected.status, FlowRunStatus::Running);
        assert!(inspected.blocker.is_none());
        assert!(inspected.status_reason.is_none());
        assert_eq!(fs::read(&state_path).unwrap(), before_read);
        let done = advance_workflow_run(
            &paths, &ws, &wf, "old-run", None, false, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert_eq!(done.status, FlowRunStatus::Completed);
        let saved_raw = fs::read_to_string(&state_path).unwrap();
        assert!(!saved_raw.contains("approved_stages"));
        assert!(!saved_raw.contains("stage_approvals"));
        assert!(!saved_raw.contains("require_approval"));
        let saved_json: serde_json::Value = serde_json::from_str(&saved_raw).unwrap();
        assert_eq!(saved_json["status"].as_str(), Some("completed"));
    }

    #[test]
    fn legacy_awaiting_migration_preserves_real_gate_and_rollback_messages() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf =
            new_blank_workflow_definition("legacy-gates", "Legacy Gates", "", vec![]).unwrap();
        wf.stages[0].outputs = vec!["out.md".into()];

        start_workflow_run(
            &ws,
            &wf,
            "legacy-wait",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let wait_path = ws.join(".preen/flow/legacy-wait/state.json");
        let mut wait_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&wait_path).unwrap()).unwrap();
        assert!(wait_json.get("state_root").is_some());
        wait_json["status"] = serde_json::json!("awaiting_approval");
        wait_json["last_gate_error"] = serde_json::json!("旧审批阻塞");
        atomic_write_str(&wait_path, &wait_json.to_string()).unwrap();
        let loaded_wait = load_flow_run_state(&ws, "legacy-wait").unwrap();
        assert_eq!(loaded_wait.status, FlowRunStatus::Running);
        assert!(loaded_wait.last_gate_error.is_none());
        let blocked = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "legacy-wait",
            None,
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(blocked.status, FlowRunStatus::BlockedGate);
        assert!(blocked.blocker.is_some());
        let saved_blocked: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&wait_path).unwrap()).unwrap();
        assert_eq!(saved_blocked["status"].as_str(), Some("blocked_gate"));
        assert!(!saved_blocked["last_gate_error"].is_null());

        wait_json["status"] = serde_json::json!("unknown_status");
        atomic_write_str(&wait_path, &wait_json.to_string()).unwrap();
        assert!(load_flow_run_state(&ws, "legacy-wait").is_err());

        start_workflow_run(
            &ws,
            &wf,
            "notice-run",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let notice_path = ws.join(".preen/flow/notice-run/state.json");
        let mut notice_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&notice_path).unwrap()).unwrap();
        notice_json["status"] = serde_json::json!("running");
        notice_json["last_gate_error"] = serde_json::json!("回跳修复通知");
        atomic_write_str(&notice_path, &notice_json.to_string()).unwrap();
        let running_state = load_flow_run_state(&ws, "notice-run").unwrap();
        assert_eq!(
            running_state.last_gate_error.as_deref(),
            Some("回跳修复通知")
        );
        let running_disp = inspect_flow_run(
            &ws,
            &wf,
            "notice-run",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(running_disp.status, FlowRunStatus::Running);
        assert_eq!(running_disp.status_reason.as_deref(), Some("回跳修复通知"));
        assert!(running_disp.blocker.is_none());

        notice_json["status"] = serde_json::json!("blocked_gate");
        notice_json["last_gate_error"] = serde_json::json!("确定性门禁未通过");
        atomic_write_str(&notice_path, &notice_json.to_string()).unwrap();
        let gate_state = load_flow_run_state(&ws, "notice-run").unwrap();
        assert_eq!(
            gate_state.last_gate_error.as_deref(),
            Some("确定性门禁未通过")
        );
        let gate_disp = inspect_flow_run(
            &ws,
            &wf,
            "notice-run",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(gate_disp.status, FlowRunStatus::BlockedGate);
        assert_eq!(gate_disp.blocker.as_deref(), Some("确定性门禁未通过"));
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
            5,
            AgentId::GeminiCli,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(gem_path.ends_with(".gemini/commands/flow-spec-driven-dev.toml"));
        assert!(fs::read_to_string(&gem_path).unwrap().contains("prompt ="));

        // 2. Legacy owned Claude `.js` migrates to a sidecar `SKILL.md` and removes the old file.
        let claude_js = paths.home_dir.join(".claude/workflows/spec-driven-dev.js");
        atomic_write_str(&claude_js, "export default async function run() {}\n").unwrap();
        let old_content = fs::read_to_string(&claude_js).unwrap();
        ledger_map.entry(AgentId::ClaudeCode).or_default().insert(
            wf.id.clone(),
            ManagedWorkflowRecord {
                artifact_path: claude_js.clone(),
                format: "Claude Dynamic Workflow (.js)".into(),
                content_hash: sha256_hex(&old_content),
                updated_at: Utc::now(),
                compile_key: None,
                compile_mode: None,
                definition_hash: None,
            },
        );
        let claude_skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            5,
            AgentId::ClaudeCode,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(claude_skill.ends_with("flow-spec-driven-dev/SKILL.md"));
        assert!(!claude_js.exists());

        let kiro_yaml = paths
            .home_dir
            .join(".kiro/workflows/spec-driven-dev.workflow.yaml");
        atomic_write_str(&kiro_yaml, "name: spec-driven-dev\nsteps: []\n").unwrap();
        let old_yaml = fs::read_to_string(&kiro_yaml).unwrap();
        ledger_map.entry(AgentId::Kiro).or_default().insert(
            wf.id.clone(),
            ManagedWorkflowRecord {
                artifact_path: kiro_yaml.clone(),
                format: "Kiro Declarative DAG (.workflow.yaml)".into(),
                content_hash: sha256_hex(&old_yaml),
                updated_at: Utc::now(),
                compile_key: None,
                compile_mode: None,
                definition_hash: None,
            },
        );
        let kiro_skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            5,
            AgentId::Kiro,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(kiro_skill.ends_with("flow-spec-driven-dev/SKILL.md"));
        assert!(!kiro_yaml.exists());

        // 3. Antigravity -> `.gemini/antigravity/skills/flow-spec-driven-dev/SKILL.md`
        //    (omits `disable-model-invocation: true` so Antigravity discovers it in `<skills>`)
        let agy_skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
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

        // 3a. Kimi Code CLI 2.11.1 -> `.kimi-code/skills/flow-spec-driven-dev/SKILL.md`
        //     (includes `disable-model-invocation: true`, natively honored by 2.11.1)
        let kimi_skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            5,
            AgentId::KimiCli,
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            kimi_skill,
            paths
                .home_dir
                .join(".kimi-code")
                .join("skills")
                .join("flow-spec-driven-dev")
                .join("SKILL.md")
        );
        assert!(
            fs::read_to_string(&kimi_skill)
                .unwrap()
                .contains("disable-model-invocation: true")
        );

        // 3b. Codex -> `.codex/skills/flow-spec-driven-dev/SKILL.md` (includes `disable-model-invocation: true`)
        let codex_skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut reg,
            &mut ledger_map,
            5,
            AgentId::Codex,
            true,
        )
        .unwrap()
        .unwrap();
        let codex_body = fs::read_to_string(&codex_skill).unwrap();
        assert!(codex_body.contains("disable-model-invocation: true"));
        assert!(!codex_body.contains("step-run"));
        assert!(codex_body.contains("external-dispatch"));

        // Disable all four -> cleans up cleanly
        for a in [
            AgentId::GeminiCli,
            AgentId::ClaudeCode,
            AgentId::Antigravity,
            AgentId::KimiCli,
            AgentId::Codex,
            AgentId::Kiro,
        ] {
            set_workflow_agent_enabled(&paths, &wf, &mut reg, &mut ledger_map, 5, a, false)
                .unwrap();
        }
        assert!(!gem_path.exists());
        assert!(!claude_js.exists());
        assert!(!agy_skill.exists());
        assert!(!kimi_skill.exists());
        assert!(reg.agents.is_empty());
        assert!(ledger_map.is_empty());
    }

    #[test]
    fn workflow_validation_blocks_traversal_task_injection_and_prompt_overwrites() {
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

        let mut prompt_output = sample_spec_workflow();
        prompt_output.stages[1].outputs = vec![".preen/flow/{{slug}}/prompt-discuss.md".into()];
        assert!(prompt_output.validate().is_err());
        for reserved in [
            ".preen/flow/literal-slug/prompt-code.md",
            ".preen\\flow\\literal-slug\\PROMPT-code.md",
            ".preen/flow/literal-slug/state.json",
            ".preen/flow/literal-slug/.STATE.LOCK",
        ] {
            let mut control = sample_spec_workflow();
            control.stages[1].outputs = vec![reserved.into()];
            assert!(
                control.validate().is_err(),
                "reserved path accepted: {reserved}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn review_restart_and_archive_reject_symlink_escape() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let wf = new_blank_workflow_definition("safe", "Safe", "Safe", vec![]).unwrap();
        start_workflow_run(
            &ws,
            &wf,
            "linked-run",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &QuotaLedger::default(),
            &AgentInventorySnapshot::default(),
        )
        .unwrap();
        let run_dir = ws.join(".preen/flow/linked-run");
        let outside_run = outside.join("run");
        fs::rename(&run_dir, &outside_run).unwrap();
        symlink(&outside_run, &run_dir).unwrap();
        atomic_write_str(&outside_run.join("sentinel"), "keep").unwrap();
        assert!(
            start_workflow_run(
                &ws,
                &wf,
                "linked-run",
                "Restart",
                None,
                &providers,
                &models,
                &routing,
                &QuotaLedger::default(),
                &AgentInventorySnapshot::default(),
            )
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(outside_run.join("sentinel")).unwrap(),
            "keep"
        );

        let real = ws.join("real");
        fs::create_dir_all(&real).unwrap();
        atomic_write_str(&real.join("out.md"), "keep").unwrap();
        symlink(&real, ws.join("linked")).unwrap();
        let error = archive_artifact(&ws, Path::new("linked/out.md"), 1).unwrap_err();
        assert!(error.to_string().contains("符号链接"));
        assert_eq!(fs::read_to_string(real.join("out.md")).unwrap(), "keep");
    }

    #[test]
    fn review_disable_and_remove_refuse_drift_and_preserve_siblings() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let wf = new_blank_workflow_definition("owned", "Owned", "Owned", vec![]).unwrap();
        save_workflow_definition(&paths, &wf).unwrap();
        let mut registry = BTreeMap::new();
        let mut managed = BTreeMap::new();
        let mut entry = WorkflowRegistryEntry::default();
        let skill = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut entry,
            &mut managed,
            3,
            AgentId::Codex,
            true,
        )
        .unwrap()
        .unwrap();
        let original = fs::read_to_string(&skill).unwrap();
        let sibling = skill.parent().unwrap().join("user-notes.md");
        atomic_write_str(&sibling, "unmanaged").unwrap();
        atomic_write_str(&skill, "externally modified").unwrap();
        assert!(
            set_workflow_agent_enabled(
                &paths,
                &wf,
                &mut entry,
                &mut managed,
                3,
                AgentId::Codex,
                false,
            )
            .is_err()
        );
        assert!(skill.is_file() && sibling.is_file());
        assert!(managed.contains_key(&AgentId::Codex));
        registry.insert(wf.id.clone(), entry.clone());
        assert!(
            delete_managed_workflow(&paths, &wf.id, &mut registry, &mut managed, 3, true).is_err()
        );
        assert!(workflow_toml_path(&paths, &wf.id, None).is_file());

        atomic_write_str(&skill, &original).unwrap();
        set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut entry,
            &mut managed,
            3,
            AgentId::Codex,
            false,
        )
        .unwrap();
        assert!(!skill.exists());
        assert!(sibling.is_file());
        assert!(skill.parent().unwrap().is_dir());
        fs::remove_file(&sibling).unwrap();
        set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut entry,
            &mut managed,
            3,
            AgentId::Codex,
            true,
        )
        .unwrap();
        set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut entry,
            &mut managed,
            3,
            AgentId::Codex,
            false,
        )
        .unwrap();
        assert!(!skill.parent().unwrap().exists());
    }

    #[test]
    fn review_query_is_read_only_and_relative_roots_are_canonical() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        let relative = ws.join("relative-artifacts");
        let other = tmp.path().join("other-artifacts");
        fs::create_dir_all(&relative).unwrap();
        fs::create_dir_all(&other).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("roots", "Roots", "Roots", vec![]).unwrap();
        wf.stages[0].role = Some("code".into());
        wf.stages[0].outputs = vec!["external-out.md".into()];
        fs::create_dir_all(ws.join(".preen/worktrees/root-run/.git")).unwrap();
        atomic_write_str(&ws.join(".preen/worktrees/root-run/stale.md"), "stale").unwrap();
        start_workflow_run(
            &ws,
            &wf,
            "root-run",
            "Test",
            Some(Path::new("relative-artifacts")),
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let state = load_flow_run_state(&ws, "root-run").unwrap();
        assert_eq!(state.state_root, ws.canonicalize().unwrap());
        assert_eq!(
            state.artifact_root.unwrap(),
            relative.canonicalize().unwrap()
        );
        let state_path = ws.join(".preen/flow/root-run/state.json");
        let before = fs::read_to_string(&state_path).unwrap();
        let query = inspect_flow_run(
            &ws,
            &wf,
            "root-run",
            Some(&other),
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(
            query.prompt_file.is_none(),
            "root override must stale the old prompt"
        );
        assert_eq!(fs::read_to_string(&state_path).unwrap(), before);
        let written = write_flow_stage_prompt(
            &ws,
            &wf,
            "root-run",
            Some(&other),
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(written.prompt_file.is_some());
        let after = load_flow_run_state(&ws, "root-run").unwrap();
        assert_eq!(after.artifact_root.unwrap(), other.canonicalize().unwrap());
        atomic_write_str(&other.join("external-out.md"), "stale").unwrap();
        assert!(
            start_workflow_run(
                &ws,
                &wf,
                "root-run",
                "Restart",
                Some(&other),
                &providers,
                &models,
                &routing,
                &quota,
                &inv,
            )
            .is_err()
        );
    }

    #[test]
    fn review_prompt_freshness_and_interactive_route_are_strict() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("fresh", "Fresh", "Fresh", vec![]).unwrap();
        wf.stages[0].role = Some("code".into());
        wf.stages[0].inputs = vec!["input.md".into()];
        let started = start_workflow_run(
            &ws,
            &wf,
            "fresh-run",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(started.prompt_file.is_none());
        atomic_write_str(&ws.join("input.md"), "one").unwrap();
        let written = write_flow_stage_prompt(
            &ws,
            &wf,
            "fresh-run",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(written.prompt_file.is_some());
        write_flow_stage_prompt(
            &ws,
            &wf,
            "fresh-run",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(
            fs::read_dir(ws.join(".preen/flow/fresh-run"))
                .unwrap()
                .flatten()
                .all(|entry| !entry.file_name().to_string_lossy().contains(".attempt-"))
        );
        wf.stages[0].instruction = "Changed instruction".into();
        assert!(
            inspect_flow_run(
                &ws,
                &wf,
                "fresh-run",
                None,
                &providers,
                &models,
                &routing,
                &quota,
                &inv
            )
            .is_err()
        );
        // Legacy records did not pin a definition. Keep testing stale prompts independently.
        let mut legacy = load_flow_run_state(&ws, "fresh-run").unwrap();
        legacy.definition_hash = None;
        save_flow_run_state(&ws, &legacy).unwrap();
        let changed = inspect_flow_run(
            &ws,
            &wf,
            "fresh-run",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(changed.prompt_file.is_none());
        write_flow_stage_prompt(
            &ws,
            &wf,
            "fresh-run",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(
            ws.join(".preen/flow/fresh-run/prompt-step-1.md.attempt-1")
                .is_file()
        );
        atomic_write_str(&ws.join("input.md"), "two").unwrap();
        let stale = inspect_flow_run(
            &ws,
            &wf,
            "fresh-run",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(stale.prompt_file.is_none());

        let mut interactive = sample_spec_workflow();
        interactive.stages[1].role = Some("design".into());
        let mut state = load_flow_run_state(&ws, "fresh-run").unwrap();
        state.workflow_id = interactive.id.clone();
        state.current_stage_index = 1;
        state.current_stage_id = Some("discuss".into());
        let dispatch = build_stage_dispatch(
            &ws,
            &interactive,
            &state,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(dispatch.execution_mode, "host-interactive");
        assert!(dispatch.resolved_route.is_none());
        assert!(dispatch.prompt_file.is_none());
        state.status = FlowRunStatus::Completed;
        state.current_stage_index = 0;
        state.current_stage_id = Some("step-1".into());
        let completed = build_stage_dispatch(
            &ws, &wf, &state, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        assert!(completed.prompt_file.is_none());
    }

    #[test]
    fn self_loop_transition_reenters_stage_and_increments_visit() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("cycle", "Cycle", "Cycle", vec![]).unwrap();
        wf.stages[0].outputs = vec!["out.md".into()];
        wf.stages[0].transitions = vec![WorkflowTransition {
            match_file: "out.md".into(),
            match_pattern: "AGAIN".into(),
            goto: "step-1".into(),
        }];
        start_workflow_run(
            &ws,
            &wf,
            "cycle-run",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        atomic_write_str(&ws.join("out.md"), "AGAIN\n").unwrap();
        let cycled = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "cycle-run",
            None,
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(cycled.status, FlowRunStatus::Running);
        assert_eq!(cycled.stage_id, "step-1");
        let state = load_flow_run_state(&ws, "cycle-run").unwrap();
        assert_eq!(state.visit_counts["step-1"], 2);
        assert!(state.retry_counts.is_empty());
    }

    #[test]
    fn review_post_check_deletion_fails_and_skip_is_audited() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("checks", "Checks", "Checks", vec![]).unwrap();
        wf.stages[0].outputs = vec![".preen/flow/{{slug}}/out.md".into()];
        wf.stages[0].check_command = Some(if cfg!(windows) {
            "del /Q .preen\\flow\\{{slug}}\\out.md".into()
        } else {
            "rm .preen/flow/{{slug}}/out.md".into()
        });
        start_workflow_run(
            &ws,
            &wf,
            "delete-output",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        atomic_write_str(&ws.join(".preen/flow/delete-output/out.md"), "out").unwrap();
        assert!(
            advance_workflow_run(
                &paths,
                &ws,
                &wf,
                "delete-output",
                None,
                false,
                &providers,
                &models,
                &routing,
                &quota,
                &inv,
            )
            .is_err()
        );

        wf.stages[0].check_command = Some("exit 1".into());
        start_workflow_run(
            &ws,
            &wf,
            "skip-audit",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        atomic_write_str(&ws.join(".preen/flow/skip-audit/out.md"), "out").unwrap();
        let dispatch = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "skip-audit",
            None,
            true,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(dispatch.status, FlowRunStatus::Completed);
        assert_eq!(dispatch.checks_skipped_stages, vec!["step-1"]);
        let state = load_flow_run_state(&ws, "skip-audit").unwrap();
        assert!(state.checks_skipped_stages.contains("step-1"));

        let mut state = load_flow_run_state(&ws, "skip-audit").unwrap();
        state.status = FlowRunStatus::Running;
        state.retry_counts.insert("step-1".into(), u32::MAX);
        save_flow_run_state(&ws, &state).unwrap();
        assert!(
            advance_workflow_run(
                &paths,
                &ws,
                &wf,
                "skip-audit",
                None,
                false,
                &providers,
                &models,
                &routing,
                &quota,
                &inv,
            )
            .is_err()
        );
    }

    #[test]
    fn review_pinned_model_uses_only_its_own_provider() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let inv = AgentInventorySnapshot::default();
        let mut wf = sample_spec_workflow();
        wf.stages[0].pinned_agent = Some(ManagedAgentId::Omp);
        wf.stages[0].pinned_model = Some("gpt-6.3-astra".into());
        let mut quota = QuotaLedger::default();
        quota
            .set_provider_cooldown(
                "deepseek-api",
                chrono::Duration::minutes(30),
                Some("other provider".into()),
                Utc::now(),
            )
            .unwrap();
        let dispatch = start_workflow_run(
            &ws,
            &wf,
            "own-provider",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(!dispatch.resolved_route.as_ref().unwrap().cooled);
        quota
            .set_provider_cooldown(
                "openai-pro",
                chrono::Duration::minutes(30),
                Some("own provider".into()),
                Utc::now(),
            )
            .unwrap();
        let dispatch = build_stage_dispatch(
            &ws,
            &wf,
            &load_flow_run_state(&ws, "own-provider").unwrap(),
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert!(dispatch.resolved_route.as_ref().unwrap().cooled);
        assert_eq!(
            dispatch.resolved_route.unwrap().provider.as_deref(),
            Some("openai-pro")
        );
    }

    #[test]
    fn review_gemini_is_lossless_and_windsurf_limit_is_enforced() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let mut wf =
            new_blank_workflow_definition("quotes", "Quotes", "desc ''' untouched", vec![])
                .unwrap();
        wf.stages[0].instruction = "Keep ''' and {{task}} $1 verbatim".into();
        let gemini = compile_workflow_for_agent(&paths, &wf, AgentId::GeminiCli, false).unwrap();
        let parsed: toml::Value = toml::from_str(&gemini.content).unwrap();
        assert_eq!(parsed["description"].as_str(), Some("desc ''' untouched"));
        assert!(
            parsed["prompt"]
                .as_str()
                .unwrap()
                .contains("Keep ''' and {{task}} $1 verbatim")
        );
        assert!(!gemini.content.contains("\\\"\\\"\\\"'''"));
        let codex = compile_workflow_for_agent(&paths, &wf, AgentId::Codex, false).unwrap();
        for body in [&gemini.content, &codex.content] {
            assert!(!body.contains("$ARGUMENTS"));
            assert!(body.contains("--task '<task>'"));
        }
        let omp = compile_workflow_for_agent(&paths, &wf, AgentId::Omp, false).unwrap();
        assert!(omp.content.contains("for task: $ARGUMENTS"));
        assert!(omp.content.contains("--task '<task>'"));
        assert!(!omp.content.contains("{{task}}"));
        assert!(!omp.content.contains("$1"));
        let mut entry = WorkflowRegistryEntry::default();
        let mut managed = BTreeMap::new();
        let windsurf = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut entry,
            &mut managed,
            3,
            AgentId::Windsurf,
            true,
        )
        .unwrap()
        .unwrap();

        wf.stages[0].instruction = "x".repeat(12_001);
        assert!(
            compile_workflow_for_agent(&paths, &wf, AgentId::Windsurf, false)
                .unwrap_err()
                .to_string()
                .contains("12000")
        );
        set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut entry,
            &mut managed,
            3,
            AgentId::Windsurf,
            false,
        )
        .unwrap();
        assert!(!windsurf.exists());
    }

    #[cfg(unix)]
    #[test]
    fn rereview_mount_wrapper_parent_symlink_cannot_delete_outside() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let wf = new_blank_workflow_definition("linked-mount", "Linked", "Linked", vec![]).unwrap();
        let mut entry = WorkflowRegistryEntry::default();
        let mut managed = BTreeMap::new();
        let target = set_workflow_agent_enabled(
            &paths,
            &wf,
            &mut entry,
            &mut managed,
            3,
            AgentId::Codex,
            true,
        )
        .unwrap()
        .unwrap();
        let original = fs::read_to_string(&target).unwrap();
        fs::remove_file(&target).unwrap();
        fs::remove_dir(target.parent().unwrap()).unwrap();
        let outside = tmp.path().join("outside/flow-linked-mount");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("SKILL.md"), &original).unwrap();
        symlink(&outside, target.parent().unwrap()).unwrap();
        assert!(
            set_workflow_agent_enabled(
                &paths,
                &wf,
                &mut entry,
                &mut managed,
                3,
                AgentId::Codex,
                false,
            )
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(outside.join("SKILL.md")).unwrap(),
            original
        );
    }

    #[cfg(unix)]
    #[test]
    fn rereview_lock_leaf_and_legacy_parent_links_fail_before_access() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("repo");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("locks", "Locks", "Locks", vec![]).unwrap();
        wf.stages[0].role = Some("code".into());
        start_workflow_run(
            &ws,
            &wf,
            "lock-link",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let lock = ws.join(".preen/flow/lock-link/.state.lock");
        fs::remove_file(&lock).unwrap();
        let outside_lock = outside.join("lock");
        fs::write(&outside_lock, "untouched").unwrap();
        symlink(&outside_lock, &lock).unwrap();
        assert!(
            write_flow_stage_prompt(
                &ws,
                &wf,
                "lock-link",
                None,
                &providers,
                &models,
                &routing,
                &quota,
                &inv,
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&outside_lock).unwrap(), "untouched");

        start_workflow_run(
            &ws,
            &wf,
            "legacy-link",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        let state_path = ws.join(".preen/flow/legacy-link/state.json");
        let mut json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
        json.as_object_mut().unwrap().remove("state_root");
        json.as_object_mut().unwrap().remove("artifact_root");
        fs::write(&state_path, json.to_string()).unwrap();
        let worktrees = ws.join(".preen/worktrees");
        if worktrees.exists() {
            fs::remove_dir_all(&worktrees).unwrap();
        }
        symlink(&outside, &worktrees).unwrap();
        let state = load_flow_run_state(&ws, "legacy-link").unwrap();
        assert!(effective_artifact_root(&state).is_err());
    }

    #[test]
    fn rereview_late_external_root_with_old_outputs_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        let old = tmp.path().join("old-external");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&old).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("late-root", "Late", "Late", vec![]).unwrap();
        wf.stages[0].outputs = vec!["result.md".into()];
        start_workflow_run(
            &ws, &wf, "late-run", "Test", None, &providers, &models, &routing, &quota, &inv,
        )
        .unwrap();
        fs::write(old.join("result.md"), "stale").unwrap();
        let error = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "late-run",
            Some(&old),
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap_err();
        assert!(error.to_string().contains("当前或未来阶段"));
        assert_eq!(fs::read_to_string(old.join("result.md")).unwrap(), "stale");
    }

    #[test]
    fn rereview_workflow_identity_is_checked_under_mutation_lock() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf =
            new_blank_workflow_definition("identity", "Identity", "Identity", vec![]).unwrap();
        wf.stages[0].role = Some("code".into());
        for slug in ["wrong-next", "wrong-prompt"] {
            start_workflow_run(
                &ws, &wf, slug, "Test", None, &providers, &models, &routing, &quota, &inv,
            )
            .unwrap();
            let mut state = load_flow_run_state(&ws, slug).unwrap();
            state.workflow_id = "other-workflow".into();
            save_flow_run_state(&ws, &state).unwrap();
        }
        assert!(
            advance_workflow_run(
                &paths,
                &ws,
                &wf,
                "wrong-next",
                None,
                false,
                &providers,
                &models,
                &routing,
                &quota,
                &inv,
            )
            .is_err()
        );
        assert!(
            write_flow_stage_prompt(
                &ws,
                &wf,
                "wrong-prompt",
                None,
                &providers,
                &models,
                &routing,
                &quota,
                &inv,
            )
            .is_err()
        );
    }

    #[test]
    fn rereview_check_cannot_modify_upstream_locked_file() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf =
            new_blank_workflow_definition("upstream", "Upstream", "Upstream", vec![]).unwrap();
        wf.stages[0].outputs = vec!["spec.md".into()];
        wf.stages.push(WorkflowStage {
            id: "verify".into(),
            title: "Verify".into(),
            kind: WorkflowStageKind::Verify,
            role: None,
            pinned_agent: None,
            pinned_model: None,
            instruction: "Verify".into(),
            inputs: vec!["spec.md".into()],
            outputs: vec!["result.md".into()],
            check_command: Some(if cfg!(windows) {
                "del /Q spec.md".into()
            } else {
                "rm spec.md".into()
            }),
            on_fail_goto: None,
            transitions: vec![],
            next_stage: None,
            max_retries: 1,
            worktree_isolation: false,
            host_instruction: None,
            worker_instruction: None,
            summary: None,
        });
        start_workflow_run(
            &ws,
            &wf,
            "upstream-run",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        fs::write(ws.join("spec.md"), "original").unwrap();
        let verify = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "upstream-run",
            None,
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(verify.stage_id, "verify");
        fs::write(ws.join("result.md"), "current").unwrap();
        let blocked = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "upstream-run",
            None,
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(blocked.status, FlowRunStatus::BlockedGate);
        assert!(blocked.blocker.unwrap().contains("上游锁定契约"));
    }

    #[test]
    fn final_locked_copy_exception_rejects_current_stage_output() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        let external = tmp.path().join("external");
        fs::create_dir_all(&ws).unwrap();
        fs::create_dir_all(&external).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("shared", "Shared", "Shared", vec![]).unwrap();
        wf.stages[0].outputs = vec!["shared.md".into()];
        let mut revisit = wf.stages[0].clone();
        revisit.id = "revisit".into();
        wf.stages.push(revisit);
        start_workflow_run(
            &ws,
            &wf,
            "shared-run",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        fs::write(ws.join("shared.md"), "stale but hash matching").unwrap();
        advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "shared-run",
            None,
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        fs::write(external.join("shared.md"), "stale but hash matching").unwrap();
        let error = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "shared-run",
            Some(&external),
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap_err();
        assert!(error.to_string().contains("当前或未来阶段"));
        let state = load_flow_run_state(&ws, "shared-run").unwrap();
        assert!(state.artifact_root.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn final_enable_rejects_symlinked_empty_destination_wrapper() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let wf = new_blank_workflow_definition("write-link", "Write", "Write", vec![]).unwrap();
        let target = expected_workflow_target_path(&paths, &wf.id, AgentId::Codex).unwrap();
        let root = target.parent().unwrap().parent().unwrap();
        fs::create_dir_all(root).unwrap();
        let outside = tmp.path().join("outside-empty");
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, target.parent().unwrap()).unwrap();
        let mut entry = WorkflowRegistryEntry::default();
        let mut managed = BTreeMap::new();
        assert!(
            set_workflow_agent_enabled(
                &paths,
                &wf,
                &mut entry,
                &mut managed,
                3,
                AgentId::Codex,
                true,
            )
            .is_err()
        );
        assert!(!outside.join("SKILL.md").exists());
    }

    #[test]
    fn final_root_binding_accepts_only_matching_locked_copies() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let ws = tmp.path().join("repo");
        fs::create_dir_all(&ws).unwrap();
        let (providers, models, routing) = sample_routing_config();
        let quota = QuotaLedger::default();
        let inv = AgentInventorySnapshot::default();
        let mut wf = new_blank_workflow_definition("copies", "Copies", "Copies", vec![]).unwrap();
        wf.stages[0].outputs = vec!["spec.md".into()];
        wf.stages.push(WorkflowStage {
            id: "current".into(),
            title: "Current".into(),
            kind: WorkflowStageKind::Task,
            role: None,
            pinned_agent: None,
            pinned_model: None,
            instruction: "Current".into(),
            inputs: vec!["spec.md".into()],
            outputs: vec!["result.md".into()],
            check_command: None,
            on_fail_goto: None,
            transitions: vec![],
            next_stage: None,
            max_retries: 1,
            worktree_isolation: false,
            host_instruction: None,
            worker_instruction: None,
            summary: None,
        });

        let matching = tmp.path().join("matching");
        fs::create_dir_all(&matching).unwrap();
        start_workflow_run(
            &ws,
            &wf,
            "matching-run",
            "Test",
            None,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        fs::write(ws.join("spec.md"), "locked").unwrap();
        advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "matching-run",
            None,
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        fs::write(matching.join("spec.md"), "locked").unwrap();
        let dispatch = advance_workflow_run(
            &paths,
            &ws,
            &wf,
            "matching-run",
            Some(&matching),
            false,
            &providers,
            &models,
            &routing,
            &quota,
            &inv,
        )
        .unwrap();
        assert_eq!(dispatch.status, FlowRunStatus::BlockedGate);
        let state = load_flow_run_state(&ws, "matching-run").unwrap();
        assert_eq!(
            state.artifact_root.unwrap(),
            matching.canonicalize().unwrap()
        );

        for (slug, locked, current, expected_error) in [
            ("stale-current", "locked", Some("stale"), "当前或未来阶段"),
            ("wrong-hash", "tampered", None, "SHA-256 不匹配"),
        ] {
            start_workflow_run(
                &ws, &wf, slug, "Test", None, &providers, &models, &routing, &quota, &inv,
            )
            .unwrap();
            fs::write(ws.join("spec.md"), "locked").unwrap();
            advance_workflow_run(
                &paths, &ws, &wf, slug, None, false, &providers, &models, &routing, &quota, &inv,
            )
            .unwrap();
            let root = tmp.path().join(slug);
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("spec.md"), locked).unwrap();
            if let Some(content) = current {
                fs::write(root.join("result.md"), content).unwrap();
            }
            let error = advance_workflow_run(
                &paths,
                &ws,
                &wf,
                slug,
                Some(&root),
                false,
                &providers,
                &models,
                &routing,
                &quota,
                &inv,
            )
            .unwrap_err();
            assert!(error.to_string().contains(expected_error));
        }
    }

    #[cfg(unix)]
    #[test]
    fn mount_validation_checks_ancestor_link_before_trusted_root_missing() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        fs::create_dir_all(&paths.home_dir).unwrap();
        symlink(outside.path(), paths.home_dir.join(".gemini")).unwrap();

        let wf = new_blank_workflow_definition("chain-check", "Chain", "Chain", vec![]).unwrap();
        let target = expected_workflow_target_path(&paths, &wf.id, AgentId::GeminiCli).unwrap();
        assert!(!paths.home_dir.join(".gemini/commands").exists());
        assert!(
            validate_mount_destination_under_paths(
                &paths,
                &paths.home_dir.join(".gemini/commands"),
                &target,
            )
            .is_err()
        );

        let record = ManagedWorkflowRecord {
            artifact_path: target,
            format: "toml".into(),
            content_hash: "0".repeat(64),
            updated_at: Utc::now(),
            compile_key: None,
            compile_mode: None,
            definition_hash: None,
        };
        assert!(
            validate_owned_workflow_artifact(&paths, &wf, AgentId::GeminiCli, &record).is_err()
        );
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());

        // 自定义基准目录自身为符号链接时必须拒绝。
        let real_base = tmp.path().join("real-base");
        fs::create_dir_all(&real_base).unwrap();
        let link_base = tmp.path().join("link-base");
        symlink(&real_base, &link_base).unwrap();
        assert!(
            validate_mount_base_chain(&link_base, &link_base.join("a/b.md"), &paths.home_dir)
                .is_err()
        );
        assert!(
            validate_mount_base_chain(&real_base, &real_base.join("a/b.md"), &paths.home_dir)
                .is_ok()
        );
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
