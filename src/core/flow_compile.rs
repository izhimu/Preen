//! Skill 轻量编译（L0 Compact）与渐进加载（L1 Summary / L2 Detail）领域层。
//! 纯编译与只读/非破坏挂载计划；L0 不内联阶段指令、门禁命令或运行态数据。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::PathBuf,
};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    core::{
        flow_context::{
            HostContext, HostContextRequest, InstructionDepth, WorkerContext, WorkerContextRequest,
            build_host_context, build_worker_context,
        },
        flow_tasks::{AdvisoryEnvelope, Completeness, Diagnostic},
        model::AgentId,
        registry::{OwnershipLedger, PreenConfig},
        workflow::{
            ManagedWorkflowRecord, WorkflowDefinition, WorkflowRegistryEntry, WorkflowStageKind,
            compile_workflow_for_agent, escape_yaml_double_quoted,
            expected_workflow_target_with_root, load_workflow_definition,
            render_stage_overview_markdown, sha256_hex, validate_mount_destination_under_paths,
            validate_owned_workflow_artifact, workflow_target_format_label, workflow_toml_path,
        },
    },
    i18n::Language,
    platform::{PreenPaths, acquire_exclusive_file_lock, atomic_write_str, is_link_or_junction},
};

pub const FLOW_COMPILE_PROTOCOL_VERSION: &str = "advisory-v1";
pub const FLOW_COMPILE_TEMPLATE_VERSION: &str = "compile-v2";
pub const DEFAULT_L0_TOKEN_BUDGET: usize = 600;
pub const DEFAULT_L0_MIN_REDUCTION_PCT: f64 = 50.0;
const WINDSURF_MAX_CHARS: usize = 12_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompileLevel {
    Compact,
    Summary,
    #[default]
    Detail,
    Full,
}

impl CompileLevel {
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" | "l0" => Some(Self::Compact),
            "summary" | "l1" => Some(Self::Summary),
            "detail" | "l2" => Some(Self::Detail),
            "full" => Some(Self::Full),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Summary => "summary",
            Self::Detail => "detail",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdapterFormat {
    SkillMarkdown,
    SlashMarkdown,
    GeminiToml,
}

pub fn adapter_format_for_agent(agent: AgentId) -> Result<AdapterFormat> {
    match agent {
        AgentId::GeminiCli => Ok(AdapterFormat::GeminiToml),
        AgentId::OpenCode
        | AgentId::Omp
        | AgentId::Pi
        | AgentId::Windsurf
        | AgentId::Cline
        | AgentId::RooCode
        | AgentId::Trae
        | AgentId::Cursor => Ok(AdapterFormat::SlashMarkdown),
        AgentId::ClaudeCode
        | AgentId::Codex
        | AgentId::Antigravity
        | AgentId::KimiCli
        | AgentId::VsCodeCopilot
        | AgentId::Kiro => Ok(AdapterFormat::SkillMarkdown),
        AgentId::ClaudeDesktop | AgentId::Zed => {
            bail!("客户端 `{}` 不支持本地工作流编译格式", agent.display_name())
        }
    }
}

fn default_arg_token(agent: AgentId) -> &'static str {
    match agent {
        AgentId::GeminiCli => "{{args}}",
        AgentId::Omp => "$ARGUMENTS",
        AgentId::Windsurf | AgentId::Cline | AgentId::RooCode | AgentId::Trae | AgentId::Cursor => {
            "<user-task>"
        }
        _ => "<task>",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkflowModeProfile {
    Lite,
    Std,
    Spec,
    Custom,
}

impl WorkflowModeProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lite => "lite",
            Self::Std => "std",
            Self::Spec => "spec",
            Self::Custom => "custom",
        }
    }

    fn chain_and_positioning(self) -> &'static str {
        match self {
            Self::Lite => {
                "guide → execute → check；明确单点目标，检查真实差异和验证结果；简单工作直接做，或一次 fast 委派，无需 DAG、规划文档和多轮审查。"
            }
            Self::Std => {
                "route → design → implement → test → review → accept；按风险选择审查，动态安排设计与独立写集并行；测试只载集成变更与重点，审查只载相关证据。"
            }
            Self::Spec => {
                "triage → plan → implement → test → review → finish；固定必要接口、验收和风险；高能力主控可在上下文内直接规划，仅对跨任务契约或 Flash 委派展开细节；不新增强制篇幅、强制设计文档、额外模型会审或逐阶段确认。"
            }
            Self::Custom => "按当前定义的阶段顺序推进，沿用各阶段既有条件与门禁约定。",
        }
    }
}

pub fn detect_mode_profile(def: &WorkflowDefinition) -> WorkflowModeProfile {
    if let Some(hint) = def.compile_mode_hint.as_deref() {
        match hint.trim().to_ascii_lowercase().as_str() {
            "lite" | "worker-lite" => return WorkflowModeProfile::Lite,
            "std" | "standard" | "worker-std" => return WorkflowModeProfile::Std,
            "spec" | "worker-spec" => return WorkflowModeProfile::Spec,
            "custom" => return WorkflowModeProfile::Custom,
            _ => {}
        }
    }
    if def.id.contains("worker-lite") {
        WorkflowModeProfile::Lite
    } else if def.id.contains("worker-std") {
        WorkflowModeProfile::Std
    } else if def.id.contains("worker-spec") {
        WorkflowModeProfile::Spec
    } else {
        WorkflowModeProfile::Custom
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CompileKey {
    pub protocol_version: String,
    pub template_version: String,
    pub definition_hash: String,
    pub agent: AgentId,
    pub mode: String,
    pub language: String,
}

impl CompileKey {
    pub fn new(
        def: &WorkflowDefinition,
        agent: AgentId,
        mode: impl Into<String>,
        lang: Language,
    ) -> Self {
        Self {
            protocol_version: FLOW_COMPILE_PROTOCOL_VERSION.to_string(),
            template_version: FLOW_COMPILE_TEMPLATE_VERSION.to_string(),
            definition_hash: def.definition_hash(),
            agent,
            mode: mode.into(),
            language: lang.code().to_string(),
        }
    }

    pub fn key_hash(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        let mut h = Sha256::new();
        h.update(&bytes);
        format!("{:x}", h.finalize())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StageIndexEntry {
    pub id: String,
    pub title: String,
    pub kind: WorkflowStageKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompileIr {
    pub workflow_id: String,
    pub name: String,
    pub description: String,
    pub definition_hash: String,
    pub level: CompileLevel,
    pub mode_profile: WorkflowModeProfile,
    pub language: Language,
    pub stage_index: Vec<StageIndexEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_chain: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offline_constraints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_constraints_ref: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub full_stages_markdown: String,
}

pub fn build_compile_ir(
    def: &WorkflowDefinition,
    level: CompileLevel,
    lang: Language,
) -> CompileIr {
    let mode_profile = detect_mode_profile(def);
    let custom_chain = if mode_profile == WorkflowModeProfile::Custom {
        def.stages.iter().map(|s| s.id.clone()).collect()
    } else {
        Vec::new()
    };
    CompileIr {
        workflow_id: def.id.clone(),
        name: def.name.clone(),
        description: def.description.clone(),
        definition_hash: def.definition_hash(),
        level,
        mode_profile,
        language: lang,
        stage_index: def
            .stages
            .iter()
            .map(|s| StageIndexEntry {
                id: s.id.clone(),
                title: s.title.clone(),
                kind: s.kind,
                role_hint: s
                    .role
                    .clone()
                    .or_else(|| s.pinned_agent.map(|a| a.as_str().to_string())),
                summary: s
                    .summary
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string),
            })
            .collect(),
        custom_chain,
        offline_summary: def
            .offline_summary
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string),
        offline_constraints: def
            .offline_constraints
            .iter()
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect(),
        offline_constraints_ref: def
            .offline_constraints_ref
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string),
        full_stages_markdown: if level == CompileLevel::Full {
            render_stage_overview_markdown(def)
        } else {
            String::new()
        },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompiledArtifact {
    pub format: AdapterFormat,
    pub format_label: &'static str,
    pub content: String,
}

#[derive(Serialize)]
struct GeminiCommand<'a> {
    description: &'a str,
    prompt: String,
}

fn gate_policy(profile: WorkflowModeProfile) -> &'static str {
    if profile == WorkflowModeProfile::Lite {
        "Always run the full gate through next."
    } else {
        "Use `--skip-checks` only when external CI or the host already ran the declared check."
    }
}

pub(crate) fn lite_execution_guidance(profile: WorkflowModeProfile) -> &'static str {
    if profile == WorkflowModeProfile::Lite {
        "以当前实例返回的阶段契约为准。规划时按构建范围合并测试，缩小用例集仍触发相同重编译时也算重复构建。完整构建与测试由终验门禁统一执行，勿提前手跑。局部自测和返工优先做互补的低成本检查。若契约允许且局部检查只能重复完整构建，在回执中说明原因和替代证据。共享构建目录串行使用。优先等待完成通知，无法订阅时限时退避查询。源码、配置或验证输入变化后重新验证，不得跳过终验门禁。\n"
    } else {
        ""
    }
}

fn render_legacy_skill(ir: &CompileIr, trigger_slug: &str, agent: AgentId) -> String {
    let yaml_desc = escape_yaml_double_quoted(&ir.description);
    // Antigravity 依赖 <skills> 发现入口，必须省略 disable-model-invocation: true。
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
## Sidecar Execution Protocol (`preen flow`)\n\n\
Preen owns state, routing, prompts, and deterministic gates. The host owns every agent execution and any worktree. Do not skip stages or improvise agent selection.\n\n\
1. Derive a concise 2-4 word `<short-kebab-slug>` from the raw task text and initialize the run:\n\
   ```sh\n\
   preen flow start {} --slug <short-kebab-slug> --task '<task>' --json\n\
   ```\n\
   Pass the raw task as one literal argv value through the host; never interpolate client-expanded variables into shell commands.\n\
2. Follow the returned JSON contract:\n\
   - `execution_mode == \"host-interactive\"`: execute in this chat, discuss with the user when required, and write `expected_outputs` under the artifact root.\n\
   - `execution_mode == \"external-dispatch\"`: the host dispatches the exact `resolved_route` by launching `resolved_route.binary_path` (or the host-resolved binary for `resolved_route.agent` when null) with `resolved_route.launch_args` as independent literal argv elements plus the model selection for `resolved_route.model`. Never shell-join or re-split `launch_args`. Read `prompt_file`; if absent, run `preen flow prompt <slug> --write --json`. Preserve the model and host permission boundaries: Preen adds no permission flags and never launches that agent.\n\
   - When `worktree_isolation` is true, the host creates or selects the worktree and passes its path as `--artifact-dir <path>` to every flow call. Keep the original `--cwd` for state and locks.\n\
3. On HTTP 429 or quota exhaustion, record `preen quota cooldown --model <model-id> --for 30m --json` (or `--provider <provider-id>`), then re-query `preen flow status <slug> --json`. If `resolved_route.cooled` is true, do not retry-spin; wait or ask the user to change routing.\n\
4. After the host writes outputs, advance via `preen flow next <slug> --json` with the same `--cwd` and `--artifact-dir`. {}\n\
   - `blocked_gate`: read `blocker`, repair the artifact or failed gate, then retry `next`.\n\
   - A rollback may report `status_reason` without a current `blocker`; execute the returned stage normally.\n\n\
{}\
## Stage Pipeline Reference\n\n\
{}\n",
        ir.name,
        ir.workflow_id,
        ir.description,
        ir.workflow_id,
        gate_policy(ir.mode_profile),
        lite_execution_guidance(ir.mode_profile),
        ir.full_stages_markdown
    )
}

fn render_legacy_slash_body(ir: &CompileIr, arg_token: &str, include_stages: bool) -> String {
    let yaml_desc = escape_yaml_double_quoted(&ir.description);
    let task_arg = "'<task>'";
    let (task_note, stages) = if include_stages {
        (
            "Pass task text as one literal process argument; never evaluate it as shell syntax."
                .to_string(),
            format!("### Stages\n{}\n", ir.full_stages_markdown),
        )
    } else {
        (
            "Replace the literal <task> placeholder in that command with the raw task above and pass it as one literal process argument; never evaluate it as shell syntax.".to_string(),
            "### Stages\nUse only the current stage, paths, and check commands returned by `preen flow start`, `status`, and `next`. Do not interpolate runtime variables in this template.\n".to_string(),
        )
    };
    format!(
        "---\n\
description: {yaml_desc}\n\
argument-hint: \"<task-description>\"\n\
---\n\n\
Execute Preen sidecar workflow `{}` ({}) for task: {arg_token}\n\n\
Preen owns state, routing, prompts, and gates; this host owns agent execution and worktrees.\n\
1. Derive a concise 2-4 word `<kebab-slug>` and run `preen flow start {} --slug <kebab-slug> --task {task_arg} --json`. {task_note}\n\
2. For `host-interactive`, execute here and write `expected_outputs`. For `external-dispatch`, the host dispatches the exact `resolved_route` by launching `resolved_route.binary_path` (or the host-resolved binary for `resolved_route.agent` when null) with `resolved_route.launch_args` as independent literal argv elements plus the model selection for `resolved_route.model`, and reads `prompt_file`; if absent, run `preen flow prompt <slug> --write --json`. Never shell-join or re-split `launch_args`. Preserve the model and host permission boundaries: Preen adds no permission flags and never launches the agent.\n\
3. If `worktree_isolation` is true, pass the host-selected worktree as `--artifact-dir <path>` on every flow call; keep the original `--cwd` for state and locks.\n\
4. On HTTP 429, run `preen quota cooldown --model <model-id> --for 30m --json` (or `--provider <provider-id>`), then re-query status. Never retry-spin when `resolved_route.cooled` is true.\n\
5. Run `preen flow next <slug> --json` after outputs are ready. {} On `blocked_gate`, read `blocker`, repair the artifact or failed gate, then retry.\n\n\
{}{stages}",
        ir.workflow_id,
        ir.name,
        ir.workflow_id,
        gate_policy(ir.mode_profile),
        lite_execution_guidance(ir.mode_profile)
    )
}

/// L0 正文：严格限定为模式定位、原请求字面传递、主控职责、短阶段索引与离线回退信息。
/// 不读取 `instruction`、`check_command`、重试参数或任何运行态标识。
fn render_compact_body(ir: &CompileIr) -> String {
    let profile = ir.mode_profile;
    let mut chain = profile.chain_and_positioning().to_string();
    if profile == WorkflowModeProfile::Custom && !ir.custom_chain.is_empty() {
        chain = format!("阶段序列 {}；{}", ir.custom_chain.join(" → "), chain);
    }
    let mut out = String::new();
    out.push_str(&format!("# {} 轻量入口\n\n", ir.name));
    out.push_str(&format!(
        "## 模式定位\n{profile_name}：{chain}\n",
        profile_name = profile.as_str().to_uppercase()
    ));
    out.push_str("\n## 原请求字面传递\n将用户原始请求原样作为单个字面参数传递，不拆解、不改写、不做 shell 求值或变量展开。\n");
    out.push_str("\n## 主控职责\n主控对最终结果负责：按模式推进并核对真实差异与验证结果，按需安排委派；入口只提供索引与约束，详细阶段上下文按需只读查询。\n");
    out.push_str(lite_execution_guidance(ir.mode_profile));
    out.push_str("\n## 短阶段索引\n");
    for st in &ir.stage_index {
        let mut line = format!("- `{}` · {}", st.id, st.title);
        if let Some(role) = st.role_hint.as_deref() {
            line.push_str(&format!("（角色 `{role}`）"));
        }
        if let Some(sum) = st.summary.as_deref() {
            line.push_str(&format!("：{sum}"));
        }
        out.push('\n');
        out.push_str(&line);
    }
    if ir.stage_index.is_empty() {
        out.push_str("- 无预定义阶段，按用户原始目标直接处理");
    }
    out.push_str(
        "\n\n## 离线执行与回退\n\
当 CLI 缺失、返回过晚、版本不匹配或本地引用丢失时，主控直接沿用用户原始目标、项目约束与上述模式说明继续工作，沿用宿主自身权限决策，并对无法确认的专属契约如实说明。\n\
明确禁止：循环调用 Preen；禁止将读取完整流程作为第一步；禁止为获取上下文启动额外模型。\n\
\n## 离线摘要与约束\n",
    );
    match ir.offline_summary.as_deref() {
        Some(s) => out.push_str(&format!("离线摘要：{s}\n")),
        None => out.push_str("离线摘要：（未声明显式离线摘要，按原始目标与宿主约束保守执行）\n"),
    }
    if !ir.offline_constraints.is_empty() {
        out.push_str("离线约束：\n");
        for c in &ir.offline_constraints {
            out.push_str(&format!("- {c}\n"));
        }
    }
    if let Some(r) = ir.offline_constraints_ref.as_deref() {
        out.push_str(&format!("离线约束引用（只读相对路径）：`{r}`\n"));
    }
    let short_hash: String = ir.definition_hash.chars().take(12).collect();
    out.push_str(&format!(
        "\n## 定义摘要\n短哈希：`{short_hash}`\ndefinition_hash：`{}`\n\
\n## 可选只读查询提示\n需要阶段上下文或重新编译入口时，仅作只读查询：`preen flow context` 或 `preen flow compile`。\n",
        ir.definition_hash
    ));
    out
}

pub fn render_adapter(
    ir: &CompileIr,
    agent: AgentId,
    arg_token_override: Option<&str>,
) -> Result<CompiledArtifact> {
    let format = adapter_format_for_agent(agent)?;
    let format_label = workflow_target_format_label(agent);
    let arg_token = arg_token_override.unwrap_or_else(|| default_arg_token(agent));
    let content = match (ir.level, format) {
        (CompileLevel::Full, AdapterFormat::SkillMarkdown) => {
            render_legacy_skill(ir, &format!("flow-{}", ir.workflow_id), agent)
        }
        (CompileLevel::Full, AdapterFormat::SlashMarkdown) => {
            let body = render_legacy_slash_body(ir, arg_token, agent != AgentId::Omp);
            if agent == AgentId::Windsurf {
                let count = body.chars().count();
                if count > WINDSURF_MAX_CHARS {
                    bail!(
                        "Windsurf 全局工作流超过 12000 字符上限（当前 {count} 字符），请精简阶段说明"
                    );
                }
            }
            body
        }
        (CompileLevel::Full, AdapterFormat::GeminiToml) => {
            let prompt = render_legacy_slash_body(ir, "{{args}}", true);
            toml::to_string(&GeminiCommand {
                description: &ir.description,
                prompt,
            })
            .expect("serializing Gemini strings to TOML cannot fail")
        }
        (_, AdapterFormat::SkillMarkdown) => {
            let yaml_desc = escape_yaml_double_quoted(&format!("{} 轻量入口", ir.name));
            let invocation_meta = if agent == AgentId::Antigravity {
                "user-invocable: true\n"
            } else {
                "user-invocable: true\ndisable-model-invocation: true\n"
            };
            format!(
                "---\nname: flow-{}\ndescription: {yaml_desc}\n{invocation_meta}argument-hint: \"<task-description>\"\n---\n\n任务参数：{arg_token}\n\n{}",
                ir.workflow_id,
                render_compact_body(ir)
            )
        }
        (CompileLevel::Compact, AdapterFormat::SlashMarkdown) => {
            let yaml_desc = escape_yaml_double_quoted(&ir.description);
            let body = format!(
                "---\ndescription: {yaml_desc}\nargument-hint: \"<task-description>\"\n---\n\n任务参数：{arg_token}\n\n{}",
                render_compact_body(ir)
            );
            if agent == AgentId::Windsurf && body.chars().count() > WINDSURF_MAX_CHARS {
                bail!("Windsurf 全局工作流超过 12000 字符上限");
            }
            body
        }
        (CompileLevel::Compact, AdapterFormat::GeminiToml) => {
            let prompt = format!("{{{{args}}}}\n\n{}", render_compact_body(ir));
            toml::to_string(&GeminiCommand {
                description: &ir.description,
                prompt,
            })
            .expect("serializing Gemini strings to TOML cannot fail")
        }
        (_, AdapterFormat::SlashMarkdown) => {
            let yaml_desc = escape_yaml_double_quoted(&ir.description);
            format!(
                "---\ndescription: {yaml_desc}\n---\n\n{}",
                render_compact_body(ir)
            )
        }
        (_, AdapterFormat::GeminiToml) => {
            let prompt = format!("{{{{args}}}}\n\n{}", render_compact_body(ir));
            toml::to_string(&GeminiCommand {
                description: &ir.description,
                prompt,
            })
            .expect("serializing Gemini strings to TOML cannot fail")
        }
    };
    Ok(CompiledArtifact {
        format,
        format_label,
        content,
    })
}

/// 供 `workflow.rs` 默认 `full` 渲染入口复用；OMP 模板仅展开客户端参数，不内联阶段脚本。
pub fn render_full_legacy_adapter(
    def: &WorkflowDefinition,
    agent: AgentId,
    trigger_slug: &str,
) -> String {
    let ir = build_compile_ir(def, CompileLevel::Full, Language::ZhCn);
    match adapter_format_for_agent(agent) {
        Ok(AdapterFormat::SkillMarkdown) => render_legacy_skill(&ir, trigger_slug, agent),
        Ok(AdapterFormat::SlashMarkdown) => {
            render_legacy_slash_body(&ir, default_arg_token(agent), agent != AgentId::Omp)
        }
        Ok(AdapterFormat::GeminiToml) => {
            let prompt = render_legacy_slash_body(&ir, "{{args}}", true);
            toml::to_string(&GeminiCommand {
                description: &ir.description,
                prompt,
            })
            .expect("serializing Gemini strings to TOML cannot fail")
        }
        Err(_) => String::new(),
    }
}

pub(crate) fn render_legacy_slash_markdown(def: &WorkflowDefinition, arg_token: &str) -> String {
    let ir = build_compile_ir(def, CompileLevel::Full, Language::ZhCn);
    render_legacy_slash_body(&ir, arg_token, true)
}

// ---------------------------------------------------------------------------
// L1 / L2 渐进编译
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummaryCompileOutput {
    pub context_hash: String,
    pub unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_context: Option<HostContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_markdown: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetailCompileOutput {
    pub task_ref: String,
    pub supports_progressive_load: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_context: Option<WorkerContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inline_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rendered_markdown: Option<String>,
}

// ---------------------------------------------------------------------------
// 预算与运行开销
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct TokenizerMeasurement {
    pub name: String,
    pub version: String,
    pub arg_substitution_note: String,
    pub count_boundary_note: String,
    pub l0_tokens: usize,
    pub full_tokens: usize,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct TokenizerMeta {
    pub name: String,
    pub version: String,
    pub arg_substitution_note: String,
    pub count_boundary_note: String,
}

#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct OverheadBreakdown {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_delta_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_output_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeated_send_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_input_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_entry_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_total_tokens: Option<usize>,
}

impl OverheadBreakdown {
    pub fn total_observed_tokens(&self) -> Option<usize> {
        let parts = [
            self.entry_tokens,
            self.stage_delta_tokens,
            self.tool_output_tokens,
            self.repeated_send_tokens,
            self.worker_input_tokens,
            self.retry_tokens,
        ];
        if parts.iter().all(Option::is_none) {
            return None;
        }
        Some(
            parts
                .into_iter()
                .flatten()
                .fold(0usize, usize::saturating_add),
        )
    }

    pub fn entry_shrank_but_total_grew(&self) -> bool {
        match (
            self.entry_tokens,
            self.baseline_entry_tokens,
            self.baseline_total_tokens,
            self.total_observed_tokens(),
        ) {
            (Some(entry), Some(base_entry), Some(base_total), Some(observed_total)) => {
                entry < base_entry && observed_total > base_total
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetReport {
    pub l0_bytes: usize,
    pub l0_chars: usize,
    pub full_bytes: usize,
    pub full_chars: usize,
    pub static_byte_delta: i64,
    pub static_char_delta: i64,
    pub tokenizer: Option<TokenizerMeta>,
    pub token_count: Option<usize>,
    pub full_token_count: Option<usize>,
    pub reduction_pct: Option<f64>,
    pub budget_tokens: usize,
    pub min_reduction_pct: f64,
    pub within_token_budget: Option<bool>,
    pub meets_reduction_target: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overhead: Option<OverheadBreakdown>,
    pub billing_savings_claimed: bool,
}

fn build_budget_report(
    l0_text: &str,
    full_text: &str,
    budget_tokens: usize,
    min_reduction_pct: f64,
    measurement: Option<&TokenizerMeasurement>,
    overhead: Option<OverheadBreakdown>,
    diagnostics: &mut Vec<Diagnostic>,
) -> BudgetReport {
    let l0_bytes = l0_text.len();
    let l0_chars = l0_text.chars().count();
    let full_bytes = full_text.len();
    let full_chars = full_text.chars().count();
    let (tokenizer, token_count, full_token_count, reduction_pct) = match measurement {
        Some(m) => {
            let pct = if m.full_tokens == 0 {
                diagnostics.push(diag(
                    "invalid_full_token_baseline",
                    "l0",
                    "full_tokens 基线为 0，无法计算缩减比例",
                ));
                None
            } else {
                Some((m.full_tokens as f64 - m.l0_tokens as f64) * 100.0 / m.full_tokens as f64)
            };
            (
                Some(TokenizerMeta {
                    name: m.name.clone(),
                    version: m.version.clone(),
                    arg_substitution_note: m.arg_substitution_note.clone(),
                    count_boundary_note: m.count_boundary_note.clone(),
                }),
                Some(m.l0_tokens),
                Some(m.full_tokens),
                pct,
            )
        }
        None => {
            diagnostics.push(diag(
                "tokenizer_unavailable",
                "l0",
                "未提供外部 tokenizer 测量，仅报告字节与字符数，不推算 Token 或费用节约",
            ));
            (None, None, None, None)
        }
    };
    let within_token_budget = token_count.map(|t| t <= budget_tokens);
    let meets_reduction_target = reduction_pct.map(|r| r >= min_reduction_pct);
    if within_token_budget == Some(false) {
        diagnostics.push(diag(
            "l0_budget_exceeded",
            "l0",
            format!("L0 实测 Token 超出预算上限 {budget_tokens}（仅提示）"),
        ));
    }
    if meets_reduction_target == Some(false) {
        diagnostics.push(diag(
            "l0_reduction_below_target",
            "l0",
            format!("L0 相对 full 的缩减比例低于目标 {min_reduction_pct}%（仅提示）"),
        ));
    }
    if overhead
        .as_ref()
        .is_some_and(OverheadBreakdown::entry_shrank_but_total_grew)
    {
        diagnostics.push(diag(
            "entry_shrank_total_grew",
            "overhead",
            "入口 Token 已缩短但总观测输入增大，建议检查重复拉取与任务颗粒度",
        ));
    }
    BudgetReport {
        l0_bytes,
        l0_chars,
        full_bytes,
        full_chars,
        static_byte_delta: full_bytes as i64 - l0_bytes as i64,
        static_char_delta: full_chars as i64 - l0_chars as i64,
        tokenizer,
        token_count,
        full_token_count,
        reduction_pct,
        budget_tokens,
        min_reduction_pct,
        within_token_budget,
        meets_reduction_target,
        overhead,
        billing_savings_claimed: false,
    }
}

// ---------------------------------------------------------------------------
// 统一编译入口
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CompileRequest<'a> {
    pub agent: AgentId,
    pub level: CompileLevel,
    pub lang: Language,
    pub stage: Option<&'a str>,
    pub previous_hash: Option<&'a str>,
    pub supports_progressive_load: bool,
    pub task: Option<&'a str>,
    pub slug: Option<&'a str>,
    pub visit: u32,
    pub task_id: Option<&'a str>,
    pub attempt: Option<u32>,
    pub model: Option<&'a str>,
    pub depth: InstructionDepth,
    pub task_brief: Option<&'a str>,
    pub contract_refs: &'a [String],
    pub budget_tokens: usize,
    pub min_reduction_pct: f64,
    pub tokenizer: Option<TokenizerMeasurement>,
    pub overhead: Option<OverheadBreakdown>,
}

impl Default for CompileRequest<'_> {
    fn default() -> Self {
        Self {
            agent: AgentId::ClaudeCode,
            level: CompileLevel::Compact,
            lang: Language::ZhCn,
            stage: None,
            previous_hash: None,
            supports_progressive_load: true,
            task: None,
            slug: None,
            visit: 1,
            task_id: None,
            attempt: None,
            model: None,
            depth: InstructionDepth::Detailed,
            task_brief: None,
            contract_refs: &[],
            budget_tokens: DEFAULT_L0_TOKEN_BUDGET,
            min_reduction_pct: DEFAULT_L0_MIN_REDUCTION_PCT,
            tokenizer: None,
            overhead: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompileResult {
    pub level: CompileLevel,
    pub agent: AgentId,
    pub compile_key: String,
    pub content: String,
    pub budget: BudgetReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<SummaryCompileOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<DetailCompileOutput>,
}

fn diag(code: &str, scope: impl Into<String>, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        scope: scope.into(),
        message: message.into(),
        suggestion: None,
    }
}

pub fn compile_workflow(
    _paths: &PreenPaths,
    def: &WorkflowDefinition,
    req: &CompileRequest<'_>,
) -> AdvisoryEnvelope<CompileResult> {
    let mut diagnostics = Vec::new();
    let mut completeness = Completeness::Complete;
    let stage_id = req
        .stage
        .map(str::to_string)
        .or_else(|| def.stages.first().map(|s| s.id.clone()))
        .unwrap_or_default();

    let compact_ir = build_compile_ir(def, CompileLevel::Compact, req.lang);
    if compact_ir.offline_summary.is_none() && compact_ir.offline_constraints.is_empty() {
        diagnostics.push(diag(
            "missing_safe_offline_summary",
            def.id.clone(),
            "定义缺少 offline_summary 且 offline_constraints 为空；已保持兼容编译，建议补充显式离线约束",
        ));
    }

    let (l0_text, l0_err) = match render_adapter(&compact_ir, req.agent, None) {
        Ok(a) => (a.content, None),
        Err(e) => (render_compact_body(&compact_ir), Some(e.to_string())),
    };
    if let Some(e) = &l0_err {
        diagnostics.push(diag("render_error", def.id.clone(), e.clone()));
    }
    let full_ir = build_compile_ir(def, CompileLevel::Full, req.lang);
    let full_text = match render_adapter(&full_ir, req.agent, None) {
        Ok(a) => a.content,
        Err(_) => render_legacy_slash_body(
            &full_ir,
            default_arg_token(req.agent),
            req.agent != AgentId::Omp,
        ),
    };

    let budget = build_budget_report(
        &l0_text,
        &full_text,
        req.budget_tokens,
        req.min_reduction_pct,
        req.tokenizer.as_ref(),
        req.overhead.clone(),
        &mut diagnostics,
    );
    let compile_key = CompileKey::new(def, req.agent, req.level.as_str(), req.lang).key_hash();

    let mut content = String::new();
    let mut summary_out = None;
    let mut detail_out = None;

    match req.level {
        CompileLevel::Compact => {
            if l0_err.is_some() {
                completeness = Completeness::Unavailable;
            } else {
                content = l0_text.clone();
            }
        }
        CompileLevel::Full => match render_adapter(&full_ir, req.agent, None) {
            Ok(a) => content = a.content,
            Err(e) => {
                completeness = Completeness::Unavailable;
                diagnostics.push(diag("compile_render_failed", def.id.clone(), e.to_string()));
            }
        },
        CompileLevel::Summary => {
            match build_host_context(
                def,
                &stage_id,
                &HostContextRequest {
                    task: req.task,
                    slug: req.slug,
                    visit: req.visit,
                },
            ) {
                Ok(env) => {
                    if env.completeness != Completeness::Complete {
                        completeness = env.completeness;
                    }
                    diagnostics.extend(env.diagnostics);
                    let md = env.data.rendered_markdown.clone();
                    let context_hash = sha256_hex(&md);
                    let unchanged = req.previous_hash.is_some_and(|prev| prev == context_hash);
                    if unchanged {
                        summary_out = Some(SummaryCompileOutput {
                            context_hash,
                            unchanged: true,
                            host_context: None,
                            rendered_markdown: None,
                        });
                    } else {
                        content = md.clone();
                        summary_out = Some(SummaryCompileOutput {
                            context_hash,
                            unchanged: false,
                            host_context: Some(env.data),
                            rendered_markdown: Some(md),
                        });
                    }
                }
                Err(e) => {
                    completeness = Completeness::Unavailable;
                    diagnostics.push(diag("host_context_failed", stage_id.clone(), e.to_string()));
                }
            }
        }
        CompileLevel::Detail => {
            let empty_snippets = BTreeMap::new();
            match build_worker_context(
                def,
                &stage_id,
                &WorkerContextRequest {
                    task: req.task,
                    slug: req.slug,
                    visit: req.visit,
                    task_id: req.task_id,
                    attempt: req.attempt,
                    model: req.model,
                    depth: req.depth,
                    task_brief: req.task_brief,
                    contract_refs: req.contract_refs,
                    input_snippets: &empty_snippets,
                    allowed_write: &[],
                    allowed_create: &[],
                    forbidden_write: &[],
                    acceptance_criteria: &[],
                    retry_reason: None,
                    previous_brief_ref: None,
                    max_input_tokens: None,
                    reserve_tokens: None,
                    planning_unknown: false,
                },
            ) {
                Ok(env) => {
                    if env.completeness != Completeness::Complete {
                        completeness = env.completeness;
                    }
                    diagnostics.extend(env.diagnostics);
                    let wc = env.data;
                    let task_ref = format!(
                        "{}/{}/{}/attempt-{}",
                        def.id,
                        stage_id,
                        req.task_id.unwrap_or("adhoc"),
                        req.attempt.unwrap_or(1)
                    );
                    if req.supports_progressive_load {
                        content = wc.rendered_markdown.clone();
                        detail_out = Some(DetailCompileOutput {
                            task_ref,
                            supports_progressive_load: true,
                            worker_context: Some(wc),
                            inline_summary: None,
                            rendered_markdown: Some(content.clone()),
                        });
                    } else {
                        let stage_summary = def
                            .stages
                            .iter()
                            .find(|s| s.id == stage_id)
                            .and_then(|s| s.summary.as_deref());
                        let mut local =
                            format!("# 局部任务摘要（{} · {}）\n", stage_id, wc.stage_title);
                        if let Some(s) = stage_summary.filter(|v| !v.trim().is_empty()) {
                            local.push_str(&format!("\n{s}\n"));
                        }
                        if let Some(b) = wc.task_brief.as_deref().filter(|v| !v.trim().is_empty()) {
                            local.push_str(&format!("\n任务简报：\n{b}\n"));
                        }
                        if !wc.worker_template.trim().is_empty() {
                            local.push_str(&format!("\n执行指令：\n{}\n", wc.worker_template));
                        }
                        if !wc.contract_refs.is_empty() {
                            local.push_str(&format!(
                                "\n契约引用：{}\n",
                                wc.contract_refs.join(", ")
                            ));
                        }
                        if !wc.acceptance_criteria.is_empty() {
                            local.push_str(&format!(
                                "\n验收条件：{}\n",
                                wc.acceptance_criteria.join("; ")
                            ));
                        }
                        content = local.clone();
                        detail_out = Some(DetailCompileOutput {
                            task_ref,
                            supports_progressive_load: false,
                            worker_context: None,
                            inline_summary: Some(local.clone()),
                            rendered_markdown: Some(local),
                        });
                    }
                }
                Err(e) => {
                    completeness = Completeness::Unavailable;
                    diagnostics.push(diag(
                        "worker_context_failed",
                        stage_id.clone(),
                        e.to_string(),
                    ));
                }
            }
        }
    }

    AdvisoryEnvelope::new(
        CompileResult {
            level: req.level,
            agent: req.agent,
            compile_key,
            content,
            budget,
            summary: summary_out,
            detail: detail_out,
        },
        completeness,
        diagnostics,
    )
}

// ---------------------------------------------------------------------------
// 受管挂载预览与安全应用
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountAction {
    Create,
    Update,
    UpToDate,
    UserModified,
    Unmanaged,
    Unsupported,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MountPlanItem {
    pub agent: AgentId,
    pub compile_mode: String,
    pub compile_key: String,
    pub target_path: PathBuf,
    pub action: MountAction,
    pub diff_preview: String,
    pub previous_hash: Option<String>,
    pub new_hash: Option<String>,
    pub message: String,
}

pub fn preview_compiled_mounts(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    reg_entry: &WorkflowRegistryEntry,
    managed_workflows: &BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
    requested_mode: Option<&str>,
    fallback_full: bool,
    lang: Language,
) -> AdvisoryEnvelope<Vec<MountPlanItem>> {
    let (items, diagnostics, _) = plan_mounts(
        paths,
        def,
        reg_entry,
        managed_workflows,
        requested_mode,
        fallback_full,
        lang,
    );
    wrap_mount_envelope(items, diagnostics)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMountRollback {
    pub target_path: PathBuf,
    pub written_hash: String,
    pub previous_content: Option<String>,
}

/// 仅回滚仍为本工具写入内容的普通文件，避免覆盖并发外部修改；返回逐项失败原因。
pub fn rollback_applied_mounts_checked(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    rollbacks: &[AppliedMountRollback],
) -> Vec<String> {
    rollback_applied_mounts_inner(Some((paths, def)), rollbacks)
}

pub fn rollback_applied_mounts(rollbacks: &[AppliedMountRollback]) {
    let _ = rollback_applied_mounts_inner(None, rollbacks);
}

fn rollback_applied_mounts_inner(
    ctx: Option<(&PreenPaths, &WorkflowDefinition)>,
    rollbacks: &[AppliedMountRollback],
) -> Vec<String> {
    let mut errors = Vec::new();
    for rb in rollbacks.iter().rev() {
        let res = (|| -> Result<()> {
            if let Some((paths, def)) = ctx {
                let matched_root = AgentId::ALL.iter().find_map(|agent| {
                    expected_workflow_target_with_root(paths, &def.id, *agent)
                        .ok()
                        .filter(|(_, target)| *target == rb.target_path)
                        .map(|(root, _)| root)
                });
                if let Some(root) = matched_root {
                    validate_mount_destination_under_paths(paths, &root, &rb.target_path)?;
                } else if let Some(parent) = rb.target_path.parent()
                    && let Ok(meta) = fs::symlink_metadata(parent)
                    && is_link_or_junction(&meta)
                {
                    bail!("回滚目标父目录是链接：{}", parent.display());
                }
            }
            let meta = match fs::symlink_metadata(&rb.target_path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e).context("读取回滚目标元数据失败"),
            };
            if is_link_or_junction(&meta) || !meta.is_file() {
                bail!("回滚目标不是普通文件或为链接：{}", rb.target_path.display());
            }
            let current = fs::read_to_string(&rb.target_path).context("读取回滚目标内容失败")?;
            if sha256_hex(&current) != rb.written_hash {
                bail!(
                    "回滚目标已被外部修改，拒绝覆盖：{}",
                    rb.target_path.display()
                );
            }
            match &rb.previous_content {
                Some(old) => atomic_write_str(&rb.target_path, old)?,
                None => fs::remove_file(&rb.target_path).context("删除回滚目标失败")?,
            }
            Ok(())
        })();
        if let Err(e) = res {
            errors.push(format!("{}: {e:#}", rb.target_path.display()));
        }
    }
    errors
}

struct MountRecordContext<'a> {
    reg_entry: &'a mut WorkflowRegistryEntry,
    managed_workflows: &'a mut BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
    def_id: &'a str,
    def_hash: &'a str,
    sync_modes: bool,
}

impl MountRecordContext<'_> {
    fn record(self, item: &MountPlanItem, body: &str, format_label: &str) {
        if self.sync_modes {
            self.reg_entry
                .agent_compile_modes
                .insert(item.agent, item.compile_mode.clone());
        }
        self.managed_workflows
            .entry(item.agent)
            .or_default()
            .insert(
                self.def_id.to_string(),
                ManagedWorkflowRecord {
                    artifact_path: item.target_path.clone(),
                    format: format_label.to_string(),
                    content_hash: sha256_hex(body),
                    updated_at: Utc::now(),
                    compile_key: Some(item.compile_key.clone()),
                    compile_mode: Some(item.compile_mode.clone()),
                    definition_hash: Some(self.def_hash.to_string()),
                },
            );
    }
}

#[allow(clippy::too_many_arguments)]
pub fn apply_compiled_mounts_with_rollback(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    reg_entry: &mut WorkflowRegistryEntry,
    managed_workflows: &mut BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
    requested_mode: Option<&str>,
    fallback_full: bool,
    lang: Language,
    backup_retention: usize,
) -> (
    AdvisoryEnvelope<Vec<MountPlanItem>>,
    Vec<AppliedMountRollback>,
) {
    let (mut items, mut diagnostics, bodies_by_agent) = plan_mounts(
        paths,
        def,
        reg_entry,
        managed_workflows,
        requested_mode,
        fallback_full,
        lang,
    );
    let sync_modes = fallback_full || requested_mode.is_some();
    let def_hash = def.definition_hash();
    let mut rollbacks = Vec::new();

    for item in items.iter_mut() {
        if item.action == MountAction::UpToDate {
            if sync_modes {
                reg_entry
                    .agent_compile_modes
                    .insert(item.agent, item.compile_mode.clone());
            }
            continue;
        }
        if !matches!(item.action, MountAction::Create | MountAction::Update) {
            continue;
        }
        let Some((body, format_label)) = bodies_by_agent.get(&item.agent) else {
            continue;
        };
        let (trusted_root, _) = match expected_workflow_target_with_root(paths, &def.id, item.agent)
        {
            Ok(pair) => pair,
            Err(e) => {
                item.action = MountAction::Error;
                item.message = e.to_string();
                diagnostics.push(diag(
                    "target_resolve_failed",
                    item.agent.as_str(),
                    item.message.clone(),
                ));
                continue;
            }
        };
        if let Err(e) =
            validate_mount_destination_under_paths(paths, &trusted_root, &item.target_path)
        {
            item.action = MountAction::Error;
            item.message = format!("写入前路径校验失败：{e}");
            diagnostics.push(diag(
                "mount_path_rejected",
                item.agent.as_str(),
                item.message.clone(),
            ));
            continue;
        }

        match item.action {
            MountAction::Create => {
                let Some(parent) = item.target_path.parent() else {
                    item.action = MountAction::Error;
                    item.message = "目标路径缺少父目录".to_string();
                    diagnostics.push(diag(
                        "mount_write_failed",
                        item.agent.as_str(),
                        item.message.clone(),
                    ));
                    continue;
                };
                if let Err(e) = fs::create_dir_all(parent) {
                    item.action = MountAction::Error;
                    item.message = format!("创建父目录失败：{e}");
                    diagnostics.push(diag(
                        "mount_write_failed",
                        item.agent.as_str(),
                        item.message.clone(),
                    ));
                    continue;
                }
                if let Err(e) =
                    validate_mount_destination_under_paths(paths, &trusted_root, &item.target_path)
                {
                    item.action = MountAction::Error;
                    item.message = format!("创建父目录后路径校验失败：{e}");
                    diagnostics.push(diag(
                        "mount_path_rejected",
                        item.agent.as_str(),
                        item.message.clone(),
                    ));
                    continue;
                }
                let write_result = (|| -> std::io::Result<()> {
                    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
                    tmp.write_all(body.as_bytes())?;
                    tmp.flush()?;
                    tmp.persist_noclobber(&item.target_path)
                        .map_err(|e| e.error)?;
                    Ok(())
                })();
                match write_result {
                    Ok(()) => {
                        rollbacks.push(AppliedMountRollback {
                            target_path: item.target_path.clone(),
                            written_hash: sha256_hex(body),
                            previous_content: None,
                        });
                        MountRecordContext {
                            reg_entry,
                            managed_workflows,
                            def_id: &def.id,
                            def_hash: &def_hash,
                            sync_modes,
                        }
                        .record(item, body, format_label);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        item.action = MountAction::Unmanaged;
                        item.new_hash = None;
                        item.message = "写入前目标已被并发创建，保留原样且不覆盖".to_string();
                        diagnostics.push(diag(
                            "unmanaged_file_preserved",
                            item.agent.as_str(),
                            item.message.clone(),
                        ));
                    }
                    Err(e) => {
                        item.action = MountAction::Error;
                        item.message = format!("原子创建失败：{e}");
                        diagnostics.push(diag(
                            "mount_write_failed",
                            item.agent.as_str(),
                            item.message.clone(),
                        ));
                    }
                }
            }
            MountAction::Update => {
                let pre_snapshot: Option<(String, fs::Metadata)> = (|| {
                    if validate_mount_destination_under_paths(
                        paths,
                        &trusted_root,
                        &item.target_path,
                    )
                    .is_err()
                    {
                        return None;
                    }
                    let rec = managed_workflows
                        .get(&item.agent)
                        .and_then(|m| m.get(&def.id))?;
                    let expected_hash = item.previous_hash.as_deref()?;
                    if !matches!(
                        validate_owned_workflow_artifact(paths, def, item.agent, rec),
                        Ok(Some(_))
                    ) {
                        return None;
                    }
                    let meta = fs::symlink_metadata(&item.target_path).ok()?;
                    if is_link_or_junction(&meta) || !meta.is_file() {
                        return None;
                    }
                    let disk = fs::read_to_string(&item.target_path).ok()?;
                    if sha256_hex(&disk) != expected_hash || sha256_hex(&disk) != rec.content_hash {
                        return None;
                    }
                    Some((disk, meta))
                })();
                let Some((previous_content, before_meta)) = pre_snapshot else {
                    item.action = MountAction::UserModified;
                    item.message = "写入前受管文件已被并发修改或替换，保留原样并跳过".to_string();
                    diagnostics.push(diag(
                        "user_modified_preserved",
                        item.agent.as_str(),
                        item.message.clone(),
                    ));
                    continue;
                };
                let parent = match item.target_path.parent() {
                    Some(p) => p,
                    None => {
                        item.action = MountAction::Error;
                        item.message = "目标路径缺少父目录".to_string();
                        diagnostics.push(diag(
                            "mount_write_failed",
                            item.agent.as_str(),
                            item.message.clone(),
                        ));
                        continue;
                    }
                };
                let backup_dir = paths.agent_backup_dir(item.agent);
                if let Err(e) = write_backup_copy(
                    &item.target_path,
                    previous_content.as_bytes(),
                    &backup_dir,
                    backup_retention,
                ) {
                    item.action = MountAction::Error;
                    item.message = format!("写入备份失败：{e}");
                    diagnostics.push(diag(
                        "mount_write_failed",
                        item.agent.as_str(),
                        item.message.clone(),
                    ));
                    continue;
                }
                let tmp = tempfile::NamedTempFile::new_in(parent).and_then(|mut t| {
                    t.write_all(body.as_bytes())?;
                    t.flush()?;
                    Ok(t)
                });
                let Ok(tmp) = tmp else {
                    item.action = MountAction::Error;
                    item.message = "写入临时文件失败".to_string();
                    diagnostics.push(diag(
                        "mount_write_failed",
                        item.agent.as_str(),
                        item.message.clone(),
                    ));
                    continue;
                };
                let still_same = fs::symlink_metadata(&item.target_path)
                    .ok()
                    .filter(|m| m.is_file() && !is_link_or_junction(m))
                    .is_some_and(|after| same_file_identity(&before_meta, &after));
                if !still_same {
                    drop(tmp);
                    item.action = MountAction::UserModified;
                    item.message = "替换前受管文件元数据已变化，保留并发修改并跳过".to_string();
                    diagnostics.push(diag(
                        "user_modified_preserved",
                        item.agent.as_str(),
                        item.message.clone(),
                    ));
                    continue;
                }
                // 坦诚说明：无跨进程合作锁时 POSIX rename(2) 本身不提供内容级 CAS，
                // 但此处已做归属哈希复检 + 身份快照复检，并保证无半文件发布。
                match tmp.persist(&item.target_path) {
                    Ok(_) => {
                        rollbacks.push(AppliedMountRollback {
                            target_path: item.target_path.clone(),
                            written_hash: sha256_hex(body),
                            previous_content: Some(previous_content),
                        });
                        MountRecordContext {
                            reg_entry,
                            managed_workflows,
                            def_id: &def.id,
                            def_hash: &def_hash,
                            sync_modes,
                        }
                        .record(item, body, format_label);
                    }
                    Err(e) => {
                        item.action = MountAction::Error;
                        item.message = format!("原子替换失败：{}", e.error);
                        diagnostics.push(diag(
                            "mount_write_failed",
                            item.agent.as_str(),
                            item.message.clone(),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    (wrap_mount_envelope(items, diagnostics), rollbacks)
}

fn write_backup_copy(
    target: &std::path::Path,
    old_bytes: &[u8],
    backup_dir: &std::path::Path,
    retention: usize,
) -> Result<()> {
    fs::create_dir_all(backup_dir)
        .with_context(|| format!("创建备份目录失败：{}", backup_dir.display()))?;
    let base_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let stamp = Utc::now().format("%Y%m%d-%H%M%S-%6f");
    let bak_path = backup_dir.join(format!("{base_name}.{stamp}-{}.bak", std::process::id()));
    fs::write(&bak_path, old_bytes)
        .with_context(|| format!("写入配置备份失败：{}", bak_path.display()))?;
    let keep = retention.max(1);
    let mut files: Vec<PathBuf> = fs::read_dir(backup_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
                name.starts_with(&format!("{base_name}.")) && name.ends_with(".bak")
            })
        })
        .collect();
    files.sort();
    if files.len() > keep {
        let excess = files.len() - keep;
        for old in files.into_iter().take(excess) {
            let _ = fs::remove_file(old);
        }
    }
    Ok(())
}

fn same_file_identity(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.modified().ok() == after.modified().ok()
    }
    #[cfg(not(unix))]
    {
        before.len() == after.len() && before.modified().ok() == after.modified().ok()
    }
}

/// 仅以不覆盖方式创建新的工作流 TOML；并发已存在或父目录为链接时失败。
pub fn save_workflow_definition_noclobber(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
) -> Result<(PathBuf, String)> {
    save_workflow_definition_noclobber_with_entry(paths, def, None)
}

/// 按注册项 `file` 解析目标路径，仅以不覆盖方式创建新的工作流 TOML。
pub fn save_workflow_definition_noclobber_with_entry(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    reg_entry: Option<&WorkflowRegistryEntry>,
) -> Result<(PathBuf, String)> {
    def.validate()?;
    let toml_path = workflow_toml_path(paths, &def.id, reg_entry);
    let base_store = paths.workflows_store_dir();
    let store_dir = toml_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| base_store.clone());
    fs::create_dir_all(&store_dir)
        .with_context(|| format!("创建工作流目录失败：{}", store_dir.display()))?;
    let mut check_dirs = Vec::new();
    if store_dir.starts_with(&base_store) {
        let mut cur = store_dir.as_path();
        loop {
            check_dirs.push(cur.to_path_buf());
            if cur == base_store {
                break;
            }
            match cur.parent() {
                Some(p) => cur = p,
                None => break,
            }
        }
        check_dirs.reverse();
    } else {
        check_dirs.push(store_dir.clone());
    }
    for dir in &check_dirs {
        let dir_meta = fs::symlink_metadata(dir)
            .with_context(|| format!("读取工作流目录失败：{}", dir.display()))?;
        if is_link_or_junction(&dir_meta) || !dir_meta.is_dir() {
            bail!("工作流目录不是普通目录或为链接：{}", dir.display());
        }
    }
    let body = toml::to_string_pretty(def).context("序列化工作流 TOML 失败")?;
    let hash = sha256_hex(&body);
    let mut tmp = tempfile::NamedTempFile::new_in(&store_dir).context("创建工作流临时文件失败")?;
    tmp.write_all(body.as_bytes())
        .context("写入工作流临时文件失败")?;
    tmp.flush().context("刷新工作流临时文件失败")?;
    tmp.persist_noclobber(&toml_path).map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            anyhow::anyhow!(
                "工作流定义文件已并发存在，拒绝覆盖：{}（临时文件已自动清理）",
                toml_path.display()
            )
        } else {
            anyhow::anyhow!(
                "不覆盖创建工作流定义失败（{}）：{}；临时文件已清理",
                toml_path.display(),
                e.error
            )
        }
    })?;
    Ok((toml_path, hash))
}

/// 按 ID 或外部定义应用挂载：定义与默认客户端均在锁内解析，外部补登记绝不覆盖已有文件。
#[allow(clippy::too_many_arguments)]
pub enum MountDefinitionSource<'a> {
    ById { id: &'a str },
    External { def: &'a WorkflowDefinition },
}

/// 在注册表排他锁内完成挂载应用、工作流定义补登记与账本/配置原子持久化；任一步失败即回滚已写文件。
#[allow(clippy::too_many_arguments)]
pub fn apply_and_persist_compiled_mounts(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    target_agents: &BTreeSet<AgentId>,
    requested_mode: Option<&str>,
    fallback_full: bool,
    lang: Language,
    persist_workflow_toml_if_missing: bool,
) -> Result<AdvisoryEnvelope<Vec<MountPlanItem>>> {
    apply_and_persist_with_hooks(
        paths,
        def,
        target_agents,
        requested_mode,
        fallback_full,
        lang,
        persist_workflow_toml_if_missing,
        |p, d, entry| {
            save_workflow_definition_noclobber_with_entry(p, d, entry).map(|(path, _)| path)
        },
        |p, l| l.save_unlocked(p),
        |p, c| c.save_unlocked(p),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn apply_and_persist_compiled_mounts_from_source(
    paths: &PreenPaths,
    source: MountDefinitionSource<'_>,
    explicit_agents: Option<&BTreeSet<AgentId>>,
    requested_mode: Option<&str>,
    fallback_full: bool,
    lang: Language,
) -> Result<AdvisoryEnvelope<Vec<MountPlanItem>>> {
    let persist_if_missing = matches!(source, MountDefinitionSource::External { .. });
    apply_and_persist_source_with_hooks(
        paths,
        source,
        explicit_agents,
        requested_mode,
        fallback_full,
        lang,
        persist_if_missing,
        |p, d, entry| {
            save_workflow_definition_noclobber_with_entry(p, d, entry).map(|(path, _)| path)
        },
        |p, l| l.save_unlocked(p),
        |p, c| c.save_unlocked(p),
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_and_persist_with_hooks<F, L, C>(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    target_agents: &BTreeSet<AgentId>,
    requested_mode: Option<&str>,
    fallback_full: bool,
    lang: Language,
    persist_workflow_toml_if_missing: bool,
    save_toml: F,
    save_ledger: L,
    save_cfg: C,
) -> Result<AdvisoryEnvelope<Vec<MountPlanItem>>>
where
    F: FnOnce(&PreenPaths, &WorkflowDefinition, Option<&WorkflowRegistryEntry>) -> Result<PathBuf>,
    L: FnOnce(&PreenPaths, &OwnershipLedger) -> Result<()>,
    C: FnOnce(&PreenPaths, &PreenConfig) -> Result<()>,
{
    apply_and_persist_source_with_hooks(
        paths,
        MountDefinitionSource::External { def },
        Some(target_agents),
        requested_mode,
        fallback_full,
        lang,
        persist_workflow_toml_if_missing,
        save_toml,
        save_ledger,
        save_cfg,
    )
}

/// 为什么手动持 `paths.registry_lock_path()` 排他锁编排 load -> apply -> save_toml_noclobber -> save_ledger -> save_cfg，
/// 而不调用 `registry.rs` 的 `with_locked_registry_and_ledger`：后者在 `mutate_fn` 返回 `Err` 时
/// 直接早退且不会执行任何补偿回调（不会恢复 state.json、客户端入口或新建 TOML），无法满足本路径的原子补偿语义。
#[allow(clippy::too_many_arguments)]
fn apply_and_persist_source_with_hooks<F, L, C>(
    paths: &PreenPaths,
    source: MountDefinitionSource<'_>,
    explicit_agents: Option<&BTreeSet<AgentId>>,
    requested_mode: Option<&str>,
    fallback_full: bool,
    lang: Language,
    persist_workflow_toml_if_missing: bool,
    save_toml: F,
    save_ledger: L,
    save_cfg: C,
) -> Result<AdvisoryEnvelope<Vec<MountPlanItem>>>
where
    F: FnOnce(&PreenPaths, &WorkflowDefinition, Option<&WorkflowRegistryEntry>) -> Result<PathBuf>,
    L: FnOnce(&PreenPaths, &OwnershipLedger) -> Result<()>,
    C: FnOnce(&PreenPaths, &PreenConfig) -> Result<()>,
{
    let _guard = acquire_exclusive_file_lock(&paths.registry_lock_path())?;
    let mut locked_cfg = PreenConfig::load_or_default(paths)?;
    let mut locked_ledger = OwnershipLedger::load_or_default(paths)?;
    let ledger_path = paths.state_json_path();
    let prev_ledger_raw = if ledger_path.exists() {
        Some(fs::read(&ledger_path).context("读取原 state.json 失败")?)
    } else {
        None
    };

    let def_owned = match source {
        MountDefinitionSource::ById { id } => {
            load_workflow_definition(paths, id, locked_cfg.workflows.get(id)).with_context(
                || format!("锁内读取工作流 `{id}` 定义失败（可能已被并发删除或损坏）"),
            )?
        }
        MountDefinitionSource::External { def } => def.clone(),
    };
    let target_agents = match explicit_agents {
        Some(set) => set.clone(),
        None => locked_cfg
            .workflows
            .get(&def_owned.id)
            .map(|e| e.agents.clone())
            .unwrap_or_default(),
    };
    if target_agents.is_empty() {
        bail!(
            "工作流 `{}` 没有已启用的目标客户端，拒绝应用挂载",
            def_owned.id
        );
    }

    let target_reg_entry = locked_cfg.workflows.get(&def_owned.id).cloned();
    let mut need_save_workflow_toml = false;
    if matches!(source, MountDefinitionSource::External { .. }) && persist_workflow_toml_if_missing
    {
        let toml_path = workflow_toml_path(paths, &def_owned.id, target_reg_entry.as_ref());
        match fs::symlink_metadata(&toml_path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                need_save_workflow_toml = true;
            }
            Err(e) => {
                bail!(
                    "检查已有工作流定义文件失败（{}）：{e}；请先排查，拒绝覆盖",
                    toml_path.display()
                );
            }
            Ok(meta) => {
                if is_link_or_junction(&meta) || !meta.is_file() {
                    bail!(
                        "已存在工作流定义路径不是普通文件或为链接（{}），拒绝覆盖；请通过 `preen flow set` 处理",
                        toml_path.display()
                    );
                }
                let existing = load_workflow_definition(
                    paths,
                    &def_owned.id,
                    target_reg_entry.as_ref(),
                )
                .map_err(|e| {
                    anyhow::anyhow!(
                        "已存在工作流定义文件损坏或不可验证（{}）：{e:#}；请先排查或通过 `preen flow set` 更新，拒绝覆盖",
                        toml_path.display()
                    )
                })?;
                if existing.definition_hash() != def_owned.definition_hash() {
                    bail!(
                        "工作流 `{}` 已存在定义且内容不一致（{}）；请使用 `preen flow set` 更新定义，或传入 `--workflow <id>` 挂载已登记定义",
                        def_owned.id,
                        toml_path.display()
                    );
                }
            }
        }
    }

    let mut scoped_modes = BTreeMap::new();
    if let Some(existing_reg) = locked_cfg.workflows.get(&def_owned.id) {
        for (agent, mode) in &existing_reg.agent_compile_modes {
            if target_agents.contains(agent) {
                scoped_modes.insert(*agent, mode.clone());
            }
        }
    }
    let mut scoped = WorkflowRegistryEntry {
        agents: target_agents.clone(),
        agent_compile_modes: scoped_modes,
        ..Default::default()
    };

    let (env, rollbacks) = apply_compiled_mounts_with_rollback(
        paths,
        &def_owned,
        &mut scoped,
        &mut locked_ledger.managed_workflows,
        requested_mode,
        fallback_full,
        lang,
        locked_cfg.settings.backup_retention,
    );

    let mounted_count = env
        .data
        .iter()
        .filter(|i| {
            matches!(
                i.action,
                MountAction::Create | MountAction::Update | MountAction::UpToDate
            )
        })
        .count();
    if mounted_count > 0 {
        let entry = locked_cfg
            .workflows
            .entry(def_owned.id.clone())
            .or_default();
        for item in &env.data {
            if matches!(
                item.action,
                MountAction::Create | MountAction::Update | MountAction::UpToDate
            ) {
                entry.agents.insert(item.agent);
                if fallback_full || requested_mode.is_some() {
                    entry
                        .agent_compile_modes
                        .insert(item.agent, item.compile_mode.clone());
                }
            }
        }
    }

    let expected_toml_hash = toml::to_string_pretty(&def_owned)
        .map(|s| sha256_hex(&s))
        .unwrap_or_default();
    let mut created_workflow_toml: Option<PathBuf> = None;
    let mut rollback_extra_errors: Vec<String> = Vec::new();
    if need_save_workflow_toml && mounted_count > 0 {
        match save_toml(paths, &def_owned, target_reg_entry.as_ref()) {
            Ok(path) => created_workflow_toml = Some(path),
            Err(e) => {
                rollback_extra_errors.extend(rollback_applied_mounts_checked(
                    paths, &def_owned, &rollbacks,
                ));
                return Err(merge_rollback_error(e, rollback_extra_errors));
            }
        }
    }

    let cleanup_artifacts =
        |rollbacks: &[AppliedMountRollback], toml_path: &Option<PathBuf>| -> Vec<String> {
            let mut errs = rollback_applied_mounts_checked(paths, &def_owned, rollbacks);
            if let Some(p) = toml_path {
                if let Some(parent) = p.parent() {
                    match fs::symlink_metadata(parent) {
                        Ok(meta) if !is_link_or_junction(&meta) && meta.is_dir() => {}
                        Ok(_) => {
                            errs.push(format!(
                                "新建定义文件父目录非普通目录或为链接，拒绝删除：{}",
                                parent.display()
                            ));
                            return errs;
                        }
                        Err(e) => {
                            errs.push(format!(
                                "检查新建定义文件父目录失败（{}）：{e}",
                                parent.display()
                            ));
                            return errs;
                        }
                    }
                }
                match fs::symlink_metadata(p) {
                    Ok(meta) => {
                        if is_link_or_junction(&meta) || !meta.is_file() {
                            errs.push(format!(
                                "新建定义文件已变为非普通文件，拒绝删除：{}",
                                p.display()
                            ));
                        } else {
                            match fs::read_to_string(p) {
                                Ok(text) if sha256_hex(&text) == expected_toml_hash => {
                                    if let Err(e) = fs::remove_file(p) {
                                        errs.push(format!(
                                            "清理新建定义文件失败（{}）：{e}",
                                            p.display()
                                        ));
                                    }
                                }
                                Ok(_) => errs.push(format!(
                                    "新建定义文件内容已被外部修改，拒绝删除：{}",
                                    p.display()
                                )),
                                Err(e) => errs
                                    .push(format!("读取新建定义文件失败（{}）：{e}", p.display())),
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => errs.push(format!("检查新建定义文件失败（{}）：{e}", p.display())),
                }
            }
            errs
        };

    let restore_ledger_raw = |raw_opt: &Option<Vec<u8>>| -> Result<()> {
        match raw_opt {
            Some(raw) => {
                let parent = ledger_path.parent().context("state.json 缺少父目录")?;
                let mut tmp = tempfile::NamedTempFile::new_in(parent)
                    .context("创建 state.json 补偿临时文件失败")?;
                tmp.write_all(raw)
                    .context("写入 state.json 补偿临时文件失败")?;
                tmp.flush().context("刷新 state.json 补偿临时文件失败")?;
                tmp.persist(&ledger_path)
                    .map_err(|e| anyhow::anyhow!("原子恢复 state.json 失败：{}", e.error))?;
                Ok(())
            }
            None => match fs::remove_file(&ledger_path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e).context("删除补偿前不存在的 state.json 失败"),
            },
        }
    };

    if let Err(e) = save_ledger(paths, &locked_ledger) {
        rollback_extra_errors.extend(cleanup_artifacts(&rollbacks, &created_workflow_toml));
        return Err(merge_rollback_error(e, rollback_extra_errors));
    }

    if let Err(e) = save_cfg(paths, &locked_cfg) {
        if let Err(re) = restore_ledger_raw(&prev_ledger_raw) {
            rollback_extra_errors.push(format!("恢复 state.json 失败：{re:#}"));
        }
        rollback_extra_errors.extend(cleanup_artifacts(&rollbacks, &created_workflow_toml));
        return Err(merge_rollback_error(e, rollback_extra_errors));
    }

    Ok(env)
}

fn merge_rollback_error(err: anyhow::Error, rollback_errors: Vec<String>) -> anyhow::Error {
    if rollback_errors.is_empty() {
        err
    } else {
        anyhow::anyhow!("{err:#}；回滚异常：{}", rollback_errors.join("；"))
    }
}

fn wrap_mount_envelope(
    items: Vec<MountPlanItem>,
    diagnostics: Vec<Diagnostic>,
) -> AdvisoryEnvelope<Vec<MountPlanItem>> {
    let has_protected_or_error = items.iter().any(|i| {
        matches!(
            i.action,
            MountAction::UserModified | MountAction::Unmanaged | MountAction::Error
        )
    });
    AdvisoryEnvelope::new(
        items,
        if has_protected_or_error {
            Completeness::Partial
        } else {
            Completeness::Complete
        },
        diagnostics,
    )
}

type MountBodies = BTreeMap<AgentId, (String, &'static str)>;

fn plan_mounts(
    paths: &PreenPaths,
    def: &WorkflowDefinition,
    reg_entry: &WorkflowRegistryEntry,
    managed_workflows: &BTreeMap<AgentId, BTreeMap<String, ManagedWorkflowRecord>>,
    requested_mode: Option<&str>,
    fallback_full: bool,
    lang: Language,
) -> (Vec<MountPlanItem>, Vec<Diagnostic>, MountBodies) {
    let mut agents: BTreeSet<AgentId> = reg_entry.agents.iter().copied().collect();
    agents.extend(reg_entry.agent_compile_modes.keys().copied());

    let mut items = Vec::new();
    let mut bodies_by_agent: MountBodies = BTreeMap::new();
    let mut diagnostics = Vec::new();
    let mut compact_missing_offline_reported = false;

    for agent in agents {
        let mode = if fallback_full {
            "full".to_string()
        } else if let Some(m) = requested_mode {
            m.to_string()
        } else {
            reg_entry
                .agent_compile_modes
                .get(&agent)
                .cloned()
                .unwrap_or_else(|| "compact".to_string())
        };
        let compile_key = CompileKey::new(def, agent, mode.clone(), lang).key_hash();
        let base_item =
            |action: MountAction, target_path: PathBuf, message: String| MountPlanItem {
                agent,
                compile_mode: mode.clone(),
                compile_key: compile_key.clone(),
                target_path,
                action,
                diff_preview: String::new(),
                previous_hash: None,
                new_hash: None,
                message,
            };

        if adapter_format_for_agent(agent).is_err() {
            diagnostics.push(diag(
                "unsupported_agent",
                agent.as_str(),
                "客户端不支持本地工作流挂载",
            ));
            items.push(base_item(
                MountAction::Unsupported,
                PathBuf::new(),
                "客户端不支持本地工作流挂载".to_string(),
            ));
            continue;
        }
        let (trusted_root, target) = match expected_workflow_target_with_root(paths, &def.id, agent)
        {
            Ok(pair) => pair,
            Err(e) => {
                diagnostics.push(diag("target_resolve_failed", agent.as_str(), e.to_string()));
                items.push(base_item(MountAction::Error, PathBuf::new(), e.to_string()));
                continue;
            }
        };

        if let Err(e) = validate_mount_destination_under_paths(paths, &trusted_root, &target) {
            diagnostics.push(diag("mount_path_rejected", agent.as_str(), e.to_string()));
            items.push(base_item(MountAction::Error, target, e.to_string()));
            continue;
        }

        if mode != "compact" && mode != "full" {
            let msg = format!(
                "层级或模式 `{mode}` 不可作为持久挂载入口：仅允许 `compact` 与 `full`；summary/detail（L1/L2）仅用于运行期按需查询"
            );
            diagnostics.push(diag("invalid_mount_level", agent.as_str(), msg.clone()));
            items.push(base_item(MountAction::Error, target, msg));
            continue;
        }

        let (content, format_label) = if mode == "full" {
            match compile_workflow_for_agent(paths, def, agent, false) {
                Ok(artifact) => (artifact.content, artifact.format_label),
                Err(e) => {
                    diagnostics.push(diag("compile_failed", agent.as_str(), e.to_string()));
                    items.push(base_item(MountAction::Error, target, e.to_string()));
                    continue;
                }
            }
        } else {
            let ir = build_compile_ir(def, CompileLevel::Compact, lang);
            match render_adapter(&ir, agent, None) {
                Ok(a) => (a.content, workflow_target_format_label(agent)),
                Err(e) => {
                    diagnostics.push(diag("compile_failed", agent.as_str(), e.to_string()));
                    items.push(base_item(MountAction::Error, target, e.to_string()));
                    continue;
                }
            }
        };
        if mode == "compact"
            && !compact_missing_offline_reported
            && def
                .offline_summary
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
            && def.offline_constraints.is_empty()
        {
            diagnostics.push(diag(
                "missing_safe_offline_summary",
                def.id.clone(),
                "定义缺少 offline_summary 且 offline_constraints 为空；已保持兼容编译，建议补充显式离线约束",
            ));
            compact_missing_offline_reported = true;
        }

        let new_hash = sha256_hex(&content);
        let ledger_rec = managed_workflows
            .get(&agent)
            .and_then(|m| m.get(&def.id))
            .filter(|rec| rec.artifact_path == target);

        let mut item = base_item(MountAction::Create, target.clone(), String::new());
        item.previous_hash = ledger_rec.map(|r| r.content_hash.clone());
        item.new_hash = Some(new_hash.clone());

        match fs::symlink_metadata(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                item.action = MountAction::Create;
                item.diff_preview = diff_preview(None, &content);
                item.message = "目标不存在，将创建受管入口".to_string();
            }
            Err(e) => {
                item.action = MountAction::Error;
                item.message = format!("读取目标元数据失败：{e}");
                diagnostics.push(diag(
                    "mount_stat_error",
                    agent.as_str(),
                    item.message.clone(),
                ));
            }
            Ok(meta) => {
                if is_link_or_junction(&meta) || !meta.is_file() {
                    item.action = MountAction::Error;
                    item.message = "目标是符号链接或非普通文件，拒绝处理".to_string();
                    diagnostics.push(diag(
                        "mount_target_not_regular",
                        agent.as_str(),
                        item.message.clone(),
                    ));
                } else {
                    let disk_content = fs::read_to_string(&target).unwrap_or_default();
                    if let Some(rec) = ledger_rec {
                        match validate_owned_workflow_artifact(paths, def, agent, rec) {
                            Ok(Some(_)) => {
                                if disk_content == content {
                                    item.action = MountAction::UpToDate;
                                    item.message = "内容与受管账本一致，无需重写".to_string();
                                } else {
                                    item.action = MountAction::Update;
                                    item.diff_preview = diff_preview(Some(&disk_content), &content);
                                    item.message = "受管账本校验通过，将原子更新".to_string();
                                }
                            }
                            Ok(None) => {
                                item.action = MountAction::Create;
                                item.diff_preview = diff_preview(None, &content);
                            }
                            Err(e) => {
                                if sha256_hex(&disk_content) != rec.content_hash {
                                    item.action = MountAction::UserModified;
                                    item.new_hash = None;
                                    item.message =
                                        "受管文件已被人工或外部修改，保留原样并跳过".to_string();
                                    diagnostics.push(diag(
                                        "user_modified_preserved",
                                        agent.as_str(),
                                        format!("{}：{}", item.message, e),
                                    ));
                                } else {
                                    item.action = MountAction::Error;
                                    item.message = format!("受管文件归属校验失败：{e}");
                                    diagnostics.push(diag(
                                        "owned_validation_failed",
                                        agent.as_str(),
                                        item.message.clone(),
                                    ));
                                }
                            }
                        }
                    } else {
                        item.action = MountAction::Unmanaged;
                        item.previous_hash = None;
                        item.new_hash = None;
                        item.message = "目标位置存在未纳管文件，保留原样且不覆盖".to_string();
                        diagnostics.push(diag(
                            "unmanaged_file_preserved",
                            agent.as_str(),
                            item.message.clone(),
                        ));
                    }
                }
            }
        }

        bodies_by_agent.insert(agent, (content, format_label));
        items.push(item);
    }

    (items, diagnostics, bodies_by_agent)
}

fn diff_preview(old: Option<&str>, new: &str) -> String {
    match old {
        None => format!(
            "--- /dev/null\n+++ 新内容（{} 字符）\n{}",
            new.chars().count(),
            prefix_lines(new, '+')
        ),
        Some(prev) => {
            if prev == new {
                return String::new();
            }
            format!(
                "--- 当前受管内容\n+++ 新编译内容\n{}\n{}",
                prefix_lines(prev, '-'),
                prefix_lines(new, '+')
            )
        }
    }
}

fn prefix_lines(text: &str, sign: char) -> String {
    let mut out = String::new();
    for line in text.lines().take(80) {
        out.push(sign);
        out.push(' ');
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::workflow::{new_blank_workflow_definition, save_workflow_definition};
    use tempfile::TempDir;

    fn base_def(id: &str) -> WorkflowDefinition {
        let mut def =
            new_blank_workflow_definition(id, "Demo Flow", "desc ''' untouched", vec![]).unwrap();
        def.stages[0].instruction = "SECRET_INSTRUCTION_ONE {{task}}".into();
        def.stages[0].check_command = Some("SECRET_CHECK_COMMAND --flag".into());
        def.stages[0].summary = Some("阶段一摘要".into());
        def.stages[0].host_instruction = Some("HOST_ONLY_PROTOCOL_STEP".into());
        def.stages[0].worker_instruction = Some("WORKER_LOCAL_INSTRUCTION".into());
        def.offline_summary = Some("离线直接按原始目标交付".into());
        def.offline_constraints = vec!["禁止修改未授权目录".into()];
        def.offline_constraints_ref = Some("docs/constraints.md".into());
        def
    }

    #[test]
    fn mode_profiles_and_l0_positioning() {
        for (id, hint, expected) in [
            ("worker-lite", None, WorkflowModeProfile::Lite),
            ("other", Some("std"), WorkflowModeProfile::Std),
            ("worker-spec", None, WorkflowModeProfile::Spec),
            ("worker-std", Some("spec"), WorkflowModeProfile::Spec),
            ("plain-flow", None, WorkflowModeProfile::Custom),
        ] {
            let mut def = base_def(id);
            def.compile_mode_hint = hint.map(str::to_string);
            assert_eq!(detect_mode_profile(&def), expected);

            let tmp = TempDir::new().unwrap();
            let paths = PreenPaths::for_root(tmp.path());
            let env = compile_workflow(
                &paths,
                &def,
                &CompileRequest {
                    level: CompileLevel::Compact,
                    ..Default::default()
                },
            );
            let text = &env.data.content;
            match expected {
                WorkflowModeProfile::Lite => assert!(text.contains("guide → execute → check")),
                WorkflowModeProfile::Std => {
                    assert!(text.contains("route → design → implement → test → review → accept"))
                }
                WorkflowModeProfile::Spec => {
                    assert!(text.contains("triage → plan → implement → test → review → finish"));
                    assert!(text.contains("不新增强制篇幅"));
                }
                WorkflowModeProfile::Custom => {}
            }
        }
    }

    #[test]
    fn adapters_escaping_tokens_and_windsurf_limit() {
        assert!(adapter_format_for_agent(AgentId::ClaudeDesktop).is_err());
        assert!(adapter_format_for_agent(AgentId::Zed).is_err());

        let def = base_def("quotes");
        let full = build_compile_ir(&def, CompileLevel::Full, Language::ZhCn);

        let claude = render_adapter(&full, AgentId::ClaudeCode, None).unwrap();
        assert!(claude.content.contains("disable-model-invocation: true"));
        let ag = render_adapter(&full, AgentId::Antigravity, None).unwrap();
        assert!(!ag.content.contains("disable-model-invocation: true"));
        assert_eq!(ag.format, AdapterFormat::SkillMarkdown);
        let kimi = render_adapter(&full, AgentId::KimiCli, None).unwrap();
        assert!(kimi.content.contains("disable-model-invocation: true"));
        assert_eq!(kimi.format, AdapterFormat::SkillMarkdown);
        let compact_ir = build_compile_ir(&def, CompileLevel::Compact, Language::ZhCn);
        let kimi_compact = render_adapter(&compact_ir, AgentId::KimiCli, None).unwrap();
        assert!(
            kimi_compact
                .content
                .contains("disable-model-invocation: true")
        );
        assert_eq!(kimi_compact.format, AdapterFormat::SkillMarkdown);

        let slash_task = render_adapter(&full, AgentId::Omp, None).unwrap();
        assert!(slash_task.content.contains("for task: $ARGUMENTS"));
        assert!(slash_task.content.contains("--task '<task>'"));
        assert!(!slash_task.content.contains("{{task}}"));
        assert!(!slash_task.content.contains(&def.stages[0].instruction));

        for agent in [AgentId::ClaudeCode, AgentId::Omp, AgentId::GeminiCli] {
            let content = render_adapter(&full, agent, None).unwrap().content;
            assert!(content.contains("resolved_route.binary_path"), "{agent:?}");
            assert!(content.contains("resolved_route.launch_args"), "{agent:?}");
            assert!(
                content.contains("independent literal argv elements"),
                "{agent:?}"
            );
            assert!(content.contains("resolved_route.model"), "{agent:?}");
            assert!(content.contains("never launches"), "{agent:?}");
            assert!(!content.contains("--auto"), "{agent:?}");
            assert!(
                !content.contains("dangerously-skip-permissions"),
                "{agent:?}"
            );
        }

        let slash_user = render_adapter(&full, AgentId::Cline, Some("<user-task>")).unwrap();
        assert!(slash_user.content.contains("for task: <user-task>"));

        let gem = render_adapter(&full, AgentId::GeminiCli, None).unwrap();
        let parsed: toml::Value = toml::from_str(&gem.content).unwrap();
        assert_eq!(parsed["description"].as_str(), Some("desc ''' untouched"));
        let prompt = parsed["prompt"].as_str().unwrap();
        assert!(prompt.contains("{{args}}"));
        assert!(prompt.contains("--task '<task>'"));
        assert!(!gem.content.contains("\\\"\\\"\\\"'''"));

        let mut big = def.clone();
        big.stages[0].instruction = "x".repeat(12_001);
        let big_ir = build_compile_ir(&big, CompileLevel::Full, Language::ZhCn);
        let err = render_adapter(&big_ir, AgentId::Windsurf, Some("<user-task>")).unwrap_err();
        assert!(err.to_string().contains("12000"));
    }

    #[test]
    fn compact_l0_no_leak_no_runtime_and_missing_offline_diag() {
        let def = base_def("worker-std");
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let env = compile_workflow(
            &paths,
            &def,
            &CompileRequest {
                level: CompileLevel::Compact,
                ..Default::default()
            },
        );
        let body = &env.data.content;
        assert!(!body.contains("SECRET_INSTRUCTION_ONE"));
        assert!(!body.contains("SECRET_CHECK_COMMAND"));
        assert!(!body.contains("{{task}}"));
        assert!(!body.contains("{{slug}}"));
        assert!(!body.contains("--task"));
        assert!(!body.contains("run_id"));
        assert!(!body.contains("attempt"));
        assert!(body.contains(&def.definition_hash()));
        assert!(body.contains(&def.definition_hash()[..12]));
        assert!(body.contains("离线直接按原始目标交付"));
        assert!(body.contains("禁止修改未授权目录"));
        assert!(body.contains("docs/constraints.md"));
        assert!(body.contains("循环调用 Preen"));
        assert!(body.contains("读取完整流程"));
        assert!(body.contains("额外模型"));
        assert!(
            !env.diagnostics
                .iter()
                .any(|d| d.code == "missing_safe_offline_summary")
        );
        assert!(env.data.budget.token_count.is_none());
        assert!(!env.data.budget.billing_savings_claimed);

        let mut bare = base_def("bare");
        bare.offline_summary = None;
        bare.offline_constraints.clear();
        let bare_env = compile_workflow(
            &paths,
            &bare,
            &CompileRequest {
                level: CompileLevel::Compact,
                ..Default::default()
            },
        );
        assert!(
            bare_env
                .diagnostics
                .iter()
                .any(|d| d.code == "missing_safe_offline_summary")
        );
        assert!(!bare_env.data.content.is_empty());
    }

    #[test]
    fn summary_l1_hash_and_previous_hash_dedup() {
        let mut def = base_def("split");
        def.host_protocol = Some("HOST_ONLY_PROTOCOL_RULES".into());
        def.stages[0].host_instruction = Some("HOST_ONLY_PROTOCOL_STEP {{task}}".into());
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let req1 = CompileRequest {
            level: CompileLevel::Summary,
            stage: Some(def.stages[0].id.as_str()),
            task: Some("fix A"),
            slug: Some("fix-a"),
            ..Default::default()
        };
        let e1 = compile_workflow(&paths, &def, &req1);
        let s1 = e1.data.summary.clone().unwrap();
        assert!(!s1.unchanged);
        assert!(s1.rendered_markdown.is_some() && s1.host_context.is_some());
        assert!(!s1.context_hash.is_empty());

        let req2 = CompileRequest {
            previous_hash: Some(s1.context_hash.as_str()),
            ..req1.clone()
        };
        let e2 = compile_workflow(&paths, &def, &req2);
        let s2 = e2.data.summary.clone().unwrap();
        assert!(s2.unchanged);
        assert_eq!(s2.context_hash, s1.context_hash);
        assert!(s2.rendered_markdown.is_none() && s2.host_context.is_none());

        let req3 = CompileRequest {
            task: Some("fix B"),
            ..req2
        };
        let e3 = compile_workflow(&paths, &def, &req3);
        assert_ne!(e3.data.summary.unwrap().context_hash, s1.context_hash);
    }

    #[test]
    fn detail_l2_task_attempt_isolation_and_local_fallback() {
        let mut def = base_def("split");
        def.host_protocol = Some("TOP_SECRET_HOST_PROTOCOL".into());
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());

        let make_req = |attempt: u32, progressive: bool| CompileRequest {
            level: CompileLevel::Detail,
            stage: Some(def.stages[0].id.as_str()),
            task_id: Some("T07"),
            attempt: Some(attempt),
            task_brief: Some("LOCAL_TASK_BRIEF_BODY"),
            supports_progressive_load: progressive,
            ..Default::default()
        };
        let d1 = compile_workflow(&paths, &def, &make_req(1, true))
            .data
            .detail
            .unwrap();
        let d2 = compile_workflow(&paths, &def, &make_req(2, true))
            .data
            .detail
            .unwrap();
        assert_ne!(d1.task_ref, d2.task_ref);
        assert!(d2.task_ref.contains("T07") && d2.task_ref.contains("attempt-2"));
        assert!(d1.worker_context.is_some());

        let nf = compile_workflow(&paths, &def, &make_req(3, false));
        let out = nf.data.detail.unwrap();
        assert!(!out.supports_progressive_load);
        assert!(out.worker_context.is_none());
        let inline = out.inline_summary.unwrap();
        assert!(inline.contains("LOCAL_TASK_BRIEF_BODY"));
        assert!(inline.contains("WORKER_LOCAL_INSTRUCTION"));
        assert!(!inline.contains("TOP_SECRET_HOST_PROTOCOL"));
        assert!(!inline.contains("HOST_ONLY_PROTOCOL_STEP"));
        assert!(!out.task_ref.is_empty() && out.task_ref.ends_with("attempt-3"));
        assert!(!inline.contains("task-2") && !inline.contains("T06"));
    }

    #[test]
    fn budget_measurement_overhead_and_compile_key() {
        let def = base_def("budget");
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());

        let no_tok = compile_workflow(
            &paths,
            &def,
            &CompileRequest {
                level: CompileLevel::Compact,
                ..Default::default()
            },
        );
        let b = &no_tok.data.budget;
        assert!(b.l0_chars > 0 && b.l0_bytes >= b.l0_chars);
        assert!(b.l0_bytes > 0 && b.full_bytes > b.l0_bytes);
        assert!(b.static_byte_delta > 0 && b.static_char_delta > 0);
        assert!(
            b.token_count.is_none() && b.full_token_count.is_none() && b.reduction_pct.is_none()
        );
        assert!(b.within_token_budget.is_none() && b.meets_reduction_target.is_none());
        assert!(
            no_tok
                .diagnostics
                .iter()
                .any(|d| d.code == "tokenizer_unavailable")
        );

        let over = compile_workflow(
            &paths,
            &def,
            &CompileRequest {
                level: CompileLevel::Compact,
                tokenizer: Some(TokenizerMeasurement {
                    name: "ext-bpe".into(),
                    version: "1.2".into(),
                    arg_substitution_note: "no runtime args".into(),
                    count_boundary_note: "utf8 text".into(),
                    l0_tokens: 700,
                    full_tokens: 1000,
                }),
                overhead: Some(OverheadBreakdown {
                    entry_tokens: Some(100),
                    baseline_entry_tokens: Some(200),
                    stage_delta_tokens: Some(1200),
                    baseline_total_tokens: Some(1000),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        assert_eq!(over.data.budget.token_count, Some(700));
        assert_eq!(over.data.budget.within_token_budget, Some(false));
        assert_eq!(over.data.budget.meets_reduction_target, Some(false));
        assert!(over.data.budget.reduction_pct.unwrap() - 30.0 < 1e-9);
        assert!(
            over.diagnostics
                .iter()
                .any(|d| d.code == "l0_budget_exceeded")
        );
        assert!(
            over.diagnostics
                .iter()
                .any(|d| d.code == "l0_reduction_below_target")
        );
        assert!(
            over.diagnostics
                .iter()
                .any(|d| d.code == "entry_shrank_total_grew")
        );
        assert_eq!(
            over.data
                .budget
                .overhead
                .as_ref()
                .unwrap()
                .total_observed_tokens(),
            Some(1300)
        );

        // 缺 baseline_entry_tokens 时不误报；入口持平/增长而总输入增长时不误报。
        let no_base_entry = OverheadBreakdown {
            entry_tokens: Some(100),
            stage_delta_tokens: Some(1200),
            baseline_total_tokens: Some(1000),
            ..Default::default()
        };
        assert!(!no_base_entry.entry_shrank_but_total_grew());
        for entry in [200, 250] {
            let o = OverheadBreakdown {
                entry_tokens: Some(entry),
                baseline_entry_tokens: Some(200),
                stage_delta_tokens: Some(1200),
                baseline_total_tokens: Some(1000),
                ..Default::default()
            };
            assert!(!o.entry_shrank_but_total_grew());
            let env = compile_workflow(
                &paths,
                &def,
                &CompileRequest {
                    level: CompileLevel::Compact,
                    overhead: Some(o),
                    ..Default::default()
                },
            );
            assert!(
                !env.diagnostics
                    .iter()
                    .any(|d| d.code == "entry_shrank_total_grew")
            );
        }
        let no_base_env = compile_workflow(
            &paths,
            &def,
            &CompileRequest {
                level: CompileLevel::Compact,
                overhead: Some(no_base_entry),
                ..Default::default()
            },
        );
        assert!(
            !no_base_env
                .diagnostics
                .iter()
                .any(|d| d.code == "entry_shrank_total_grew")
        );

        // l0_tokens > full_tokens 时返回负缩减比例（-100.0）并触发预算与缩减告警。
        let negative = compile_workflow(
            &paths,
            &def,
            &CompileRequest {
                level: CompileLevel::Compact,
                tokenizer: Some(TokenizerMeasurement {
                    name: "ext-bpe".into(),
                    version: "1.2".into(),
                    arg_substitution_note: "none".into(),
                    count_boundary_note: "utf8".into(),
                    l0_tokens: 700,
                    full_tokens: 350,
                }),
                ..Default::default()
            },
        );
        assert_eq!(negative.data.budget.reduction_pct, Some(-100.0));
        assert_eq!(negative.data.budget.meets_reduction_target, Some(false));
        assert_eq!(negative.data.budget.within_token_budget, Some(false));
        assert!(
            negative
                .diagnostics
                .iter()
                .any(|d| d.code == "l0_budget_exceeded")
        );
        assert!(
            negative
                .diagnostics
                .iter()
                .any(|d| d.code == "l0_reduction_below_target")
        );

        let good = compile_workflow(
            &paths,
            &def,
            &CompileRequest {
                level: CompileLevel::Compact,
                tokenizer: Some(TokenizerMeasurement {
                    name: "ext-bpe".into(),
                    version: "1.2".into(),
                    arg_substitution_note: "none".into(),
                    count_boundary_note: "utf8".into(),
                    l0_tokens: 120,
                    full_tokens: 1000,
                }),
                ..Default::default()
            },
        );
        assert_eq!(good.data.budget.within_token_budget, Some(true));
        assert_eq!(good.data.budget.meets_reduction_target, Some(true));

        let k1 = CompileKey::new(&def, AgentId::ClaudeCode, "compact", Language::ZhCn);
        let k2 = CompileKey::new(&def, AgentId::ClaudeCode, "compact", Language::ZhCn);
        let k3 = CompileKey::new(&def, AgentId::ClaudeCode, "full", Language::ZhCn);
        let k4 = CompileKey::new(&def, AgentId::Codex, "compact", Language::ZhCn);
        assert_eq!(k1.key_hash(), k2.key_hash());
        assert_ne!(k1.key_hash(), k3.key_hash());
        assert_ne!(k1.key_hash(), k4.key_hash());
    }

    #[test]
    fn mount_preview_apply_user_modified_unmanaged_and_per_client_modes() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let mut def = base_def("mount-demo");
        let mut reg = WorkflowRegistryEntry::default();
        reg.agents.insert(AgentId::ClaudeCode);
        reg.agents.insert(AgentId::GeminiCli);
        let mut ledger = BTreeMap::new();

        let pv = preview_compiled_mounts(&paths, &def, &reg, &ledger, None, false, Language::ZhCn);
        assert_eq!(pv.data.len(), 2);
        assert!(pv.data.iter().all(|i| i.action == MountAction::Create));
        assert!(!pv.data[0].diff_preview.is_empty());
        for item in &pv.data {
            assert!(!item.target_path.exists(), "preview 不得写盘");
        }

        let ap = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            None,
            false,
            Language::ZhCn,
            3,
        )
        .0;
        assert_eq!(ap.completeness, Completeness::Complete);
        assert!(ap.data.iter().all(|i| i.action == MountAction::Create));
        for item in &ap.data {
            assert!(item.target_path.exists());
            let rec = &ledger[&item.agent][&def.id];
            assert_eq!(rec.compile_mode.as_deref(), Some("compact"));
            assert!(rec.compile_key.is_some() && rec.definition_hash.is_some());
        }

        let again = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            None,
            false,
            Language::ZhCn,
            3,
        )
        .0;
        assert!(again.data.iter().all(|i| i.action == MountAction::UpToDate));

        // 人工修改 Claude 文件，Gemini 仍应正常更新，且不中断。
        let claude_target =
            expected_workflow_target_with_root(&paths, &def.id, AgentId::ClaudeCode)
                .unwrap()
                .1;
        fs::write(&claude_target, "MANUAL EDIT PRESERVE ME").unwrap();
        def.description = "changed description for update".into();
        let ap2 = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            None,
            false,
            Language::ZhCn,
            3,
        )
        .0;
        assert_eq!(ap2.completeness, Completeness::Partial);
        let cl_item = ap2
            .data
            .iter()
            .find(|i| i.agent == AgentId::ClaudeCode)
            .unwrap();
        let gm_item = ap2
            .data
            .iter()
            .find(|i| i.agent == AgentId::GeminiCli)
            .unwrap();
        assert_eq!(cl_item.action, MountAction::UserModified);
        assert_eq!(gm_item.action, MountAction::Update);
        assert_eq!(
            fs::read_to_string(&claude_target).unwrap(),
            "MANUAL EDIT PRESERVE ME"
        );
        assert!(
            ap2.diagnostics
                .iter()
                .any(|d| d.code == "user_modified_preserved")
        );

        // 未纳管文件保留并继续其余客户端。
        let codex_target = expected_workflow_target_with_root(&paths, &def.id, AgentId::Codex)
            .unwrap()
            .1;
        fs::create_dir_all(codex_target.parent().unwrap()).unwrap();
        fs::write(&codex_target, "EXTERNAL FILE").unwrap();
        reg.agents.insert(AgentId::Codex);
        let ap3 = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            None,
            false,
            Language::ZhCn,
            3,
        )
        .0;
        let cx = ap3.data.iter().find(|i| i.agent == AgentId::Codex).unwrap();
        assert_eq!(cx.action, MountAction::Unmanaged);
        assert_eq!(fs::read_to_string(&codex_target).unwrap(), "EXTERNAL FILE");
        assert!(
            ap3.diagnostics
                .iter()
                .any(|d| d.code == "unmanaged_file_preserved")
        );

        // 按客户端回退 full 与全局 fallback_full 优先级。
        reg.agents.remove(&AgentId::Codex);
        reg.agent_compile_modes
            .insert(AgentId::Codex, "full".to_string());
        reg.agent_compile_modes
            .insert(AgentId::ClaudeCode, "compact".to_string());
        let pv_modes =
            preview_compiled_mounts(&paths, &def, &reg, &ledger, None, false, Language::ZhCn);
        let codex_mode = pv_modes
            .data
            .iter()
            .find(|i| i.agent == AgentId::Codex)
            .unwrap();
        assert_eq!(codex_mode.compile_mode, "full");
        assert_eq!(codex_mode.action, MountAction::Unmanaged);

        let pv_fb = preview_compiled_mounts(
            &paths,
            &def,
            &reg,
            &ledger,
            Some("compact"),
            true,
            Language::ZhCn,
        );
        assert!(pv_fb.data.iter().all(|i| i.compile_mode == "full"));

        let ap_req = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            Some("full"),
            false,
            Language::ZhCn,
            3,
        )
        .0;
        let _ = ap_req;
        assert_eq!(
            reg.agent_compile_modes
                .get(&AgentId::ClaudeCode)
                .map(String::as_str),
            Some("compact")
        );
        assert_eq!(
            reg.agent_compile_modes
                .get(&AgentId::GeminiCli)
                .map(String::as_str),
            Some("full")
        );
        let cl_rec = &ledger[&AgentId::ClaudeCode][&def.id];
        let cl_disk = fs::read_to_string(&cl_rec.artifact_path).unwrap();
        // 未覆盖人工修改的 Claude 文件；Gemini 已为 full。
        assert_eq!(cl_disk, "MANUAL EDIT PRESERVE ME");
        let gm_disk =
            fs::read_to_string(&ledger[&AgentId::GeminiCli][&def.id].artifact_path).unwrap();
        let full_expected =
            compile_workflow_for_agent(&paths, &def, AgentId::GeminiCli, false).unwrap();
        assert_eq!(gm_disk, full_expected.content);
    }

    #[cfg(unix)]
    #[test]
    fn mount_symlink_parent_rejected_and_others_continue() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let def = base_def("sym-mount");
        let (root, target) =
            expected_workflow_target_with_root(&paths, &def.id, AgentId::ClaudeCode).unwrap();
        fs::create_dir_all(&root).unwrap();
        symlink(outside.path(), target.parent().unwrap()).unwrap();

        let mut reg = WorkflowRegistryEntry::default();
        reg.agents.insert(AgentId::ClaudeCode);
        reg.agents.insert(AgentId::GeminiCli);
        let mut ledger = BTreeMap::new();

        let pv = preview_compiled_mounts(&paths, &def, &reg, &ledger, None, false, Language::ZhCn);
        let cl = pv
            .data
            .iter()
            .find(|i| i.agent == AgentId::ClaudeCode)
            .unwrap();
        assert_eq!(cl.action, MountAction::Error);
        assert_eq!(pv.completeness, Completeness::Partial);

        let ap = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            None,
            false,
            Language::ZhCn,
            3,
        )
        .0;
        let cl2 = ap
            .data
            .iter()
            .find(|i| i.agent == AgentId::ClaudeCode)
            .unwrap();
        assert_eq!(cl2.action, MountAction::Error);
        let gm2 = ap
            .data
            .iter()
            .find(|i| i.agent == AgentId::GeminiCli)
            .unwrap();
        assert_ne!(gm2.action, MountAction::Error);
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
    }

    #[test]
    fn legacy_serde_compat_and_compile_workflow_full_compat() {
        let rec: ManagedWorkflowRecord = serde_json::from_value(serde_json::json!({
            "artifact_path": "/tmp/x.md",
            "format": "md",
            "content_hash": "abc",
            "updated_at": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(
            rec.compile_key.is_none()
                && rec.compile_mode.is_none()
                && rec.definition_hash.is_none()
        );
        assert!(
            serde_json::to_value(&rec)
                .unwrap()
                .get("compile_key")
                .is_none()
        );

        let toml_text = "id = \"old\"\nname = \"Old\"\ndescription = \"d\"\n[[stages]]\nid = \"s1\"\ntitle = \"S1\"\n";
        let def: WorkflowDefinition = toml::from_str(toml_text).unwrap();
        assert!(def.offline_summary.is_none() && def.compile_mode_hint.is_none());
        assert_eq!(detect_mode_profile(&def), WorkflowModeProfile::Custom);
        assert_eq!(
            CompileLevel::from_str_opt("compact"),
            Some(CompileLevel::Compact)
        );
        assert_eq!(CompileLevel::Summary.as_str(), "summary");
    }

    #[test]
    fn compile_key_changes_on_every_field() {
        let def = base_def("key-fields");
        let base = CompileKey::new(&def, AgentId::ClaudeCode, "compact", Language::ZhCn);
        let mut variants = Vec::new();
        let mut v = base.clone();
        v.definition_hash = "other-hash".into();
        variants.push(v);
        let mut v = base.clone();
        v.language = Language::EnUs.code().to_string();
        variants.push(v);
        let mut v = base.clone();
        v.agent = AgentId::Codex;
        variants.push(v);
        let mut v = base.clone();
        v.mode = "full".into();
        variants.push(v);
        let mut v = base.clone();
        v.protocol_version = "other-protocol".into();
        variants.push(v);
        let mut v = base.clone();
        v.template_version = "other-template".into();
        variants.push(v);
        for variant in variants {
            assert_ne!(base.key_hash(), variant.key_hash());
        }
    }

    #[test]
    fn compile_compact_unsupported_agent_single_diagnostic() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let def = base_def("zed-compact");
        let env = compile_workflow(
            &paths,
            &def,
            &CompileRequest {
                agent: AgentId::Zed,
                level: CompileLevel::Compact,
                ..Default::default()
            },
        );
        assert_eq!(env.completeness, Completeness::Unavailable);
        let render_diags = env
            .diagnostics
            .iter()
            .filter(|d| d.code == "render_error" || d.code == "compile_render_failed")
            .count();
        assert_eq!(render_diags, 1);
    }

    #[test]
    fn apply_modes_not_polluted_by_unmanaged_unsupported_or_error() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let def = base_def("mode-sync");

        let mut reg = WorkflowRegistryEntry::default();
        reg.agents.insert(AgentId::Codex);
        reg.agents.insert(AgentId::Zed);
        reg.agent_compile_modes
            .insert(AgentId::Codex, "compact".into());
        let codex_target = expected_workflow_target_with_root(&paths, &def.id, AgentId::Codex)
            .unwrap()
            .1;
        fs::create_dir_all(codex_target.parent().unwrap()).unwrap();
        fs::write(&codex_target, "UNMANAGED").unwrap();
        let mut ledger = BTreeMap::new();
        let env = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            Some("full"),
            false,
            Language::ZhCn,
            3,
        )
        .0;
        assert_eq!(
            env.data
                .iter()
                .find(|i| i.agent == AgentId::Codex)
                .unwrap()
                .action,
            MountAction::Unmanaged
        );
        assert_eq!(
            env.data
                .iter()
                .find(|i| i.agent == AgentId::Zed)
                .unwrap()
                .action,
            MountAction::Unsupported
        );
        assert_eq!(
            reg.agent_compile_modes
                .get(&AgentId::Codex)
                .map(String::as_str),
            Some("compact")
        );
        assert!(!reg.agent_compile_modes.contains_key(&AgentId::Zed));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut wreg = WorkflowRegistryEntry::default();
            wreg.agents.insert(AgentId::Cline);
            wreg.agent_compile_modes
                .insert(AgentId::Cline, "compact".into());
            let (_, cline_target) =
                expected_workflow_target_with_root(&paths, &def.id, AgentId::Cline).unwrap();
            let cline_parent = cline_target.parent().unwrap();
            fs::create_dir_all(cline_parent).unwrap();
            fs::set_permissions(cline_parent, fs::Permissions::from_mode(0o555)).unwrap();
            let wenv = apply_compiled_mounts_with_rollback(
                &paths,
                &def,
                &mut wreg,
                &mut ledger,
                Some("full"),
                false,
                Language::ZhCn,
                3,
            )
            .0;
            fs::set_permissions(cline_parent, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(wenv.data[0].action, MountAction::Error);
            assert_eq!(
                wreg.agent_compile_modes
                    .get(&AgentId::Cline)
                    .map(String::as_str),
                Some("compact")
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn mount_dotdir_symlink_rejected_and_others_continue() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        fs::create_dir_all(&paths.home_dir).unwrap();
        symlink(outside.path(), paths.home_dir.join(".trae")).unwrap();

        let def = base_def("dotdir-sym");
        let mut reg = WorkflowRegistryEntry::default();
        reg.agents.insert(AgentId::Trae);
        reg.agents.insert(AgentId::ClaudeCode);
        let mut ledger = BTreeMap::new();

        let pv = preview_compiled_mounts(&paths, &def, &reg, &ledger, None, false, Language::ZhCn);
        assert_eq!(
            pv.data
                .iter()
                .find(|i| i.agent == AgentId::Trae)
                .unwrap()
                .action,
            MountAction::Error
        );
        assert_eq!(
            pv.data
                .iter()
                .find(|i| i.agent == AgentId::ClaudeCode)
                .unwrap()
                .action,
            MountAction::Create
        );

        let ap = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut reg,
            &mut ledger,
            None,
            false,
            Language::ZhCn,
            3,
        )
        .0;
        assert_eq!(
            ap.data
                .iter()
                .find(|i| i.agent == AgentId::Trae)
                .unwrap()
                .action,
            MountAction::Error
        );
        assert_eq!(
            ap.data
                .iter()
                .find(|i| i.agent == AgentId::ClaudeCode)
                .unwrap()
                .action,
            MountAction::Create
        );
    }

    #[test]
    fn mount_rejects_runtime_levels_with_invalid_mount_level() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let def = base_def("level-guard");
        for mode in ["summary", "detail", "l1", "l2", "unknown-x", "l0"] {
            let mut reg = WorkflowRegistryEntry::default();
            reg.agents.insert(AgentId::GeminiCli);
            reg.agents.insert(AgentId::ClaudeCode);
            let mut ledger = BTreeMap::new();
            let pv = preview_compiled_mounts(
                &paths,
                &def,
                &reg,
                &ledger,
                Some(mode),
                false,
                Language::ZhCn,
            );
            assert!(
                pv.data.iter().all(|i| i.action == MountAction::Error),
                "mode={mode}"
            );
            assert_eq!(
                pv.diagnostics
                    .iter()
                    .filter(|d| d.code == "invalid_mount_level")
                    .count(),
                2,
                "mode={mode}"
            );
            let ap = apply_compiled_mounts_with_rollback(
                &paths,
                &def,
                &mut reg,
                &mut ledger,
                Some(mode),
                false,
                Language::ZhCn,
                3,
            )
            .0;
            assert!(ap.data.iter().all(|i| i.action == MountAction::Error));
            assert_eq!(ap.completeness, Completeness::Partial);
            assert!(ledger.is_empty());
            for item in &ap.data {
                assert!(
                    !item.target_path.exists(),
                    "非法模式不得落盘：{}",
                    item.target_path.display()
                );
            }
        }

        // 客户端已存 per-client summary 配置同样拒绝。
        let mut reg = WorkflowRegistryEntry::default();
        reg.agent_compile_modes
            .insert(AgentId::GeminiCli, "detail".into());
        let pv = preview_compiled_mounts(
            &paths,
            &def,
            &reg,
            &BTreeMap::new(),
            None,
            false,
            Language::ZhCn,
        );
        assert_eq!(pv.data[0].action, MountAction::Error);
        assert!(
            pv.diagnostics
                .iter()
                .any(|d| d.code == "invalid_mount_level")
        );
    }

    #[test]
    fn mount_compact_missing_offline_summary_emitted_once_per_batch() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let mut bare = base_def("bare-mount");
        bare.offline_summary = Some("   ".into());
        bare.offline_constraints.clear();
        bare.offline_constraints_ref = None;

        let mut reg = WorkflowRegistryEntry::default();
        reg.agents.insert(AgentId::ClaudeCode);
        reg.agents.insert(AgentId::GeminiCli);
        reg.agents.insert(AgentId::Codex);

        let pv = preview_compiled_mounts(
            &paths,
            &bare,
            &reg,
            &BTreeMap::new(),
            Some("compact"),
            false,
            Language::ZhCn,
        );
        assert_eq!(
            pv.diagnostics
                .iter()
                .filter(|d| d.code == "missing_safe_offline_summary")
                .count(),
            1
        );
        assert!(pv.data.iter().all(|i| i.action == MountAction::Create));

        let full_pv = preview_compiled_mounts(
            &paths,
            &bare,
            &reg,
            &BTreeMap::new(),
            Some("full"),
            false,
            Language::ZhCn,
        );
        assert!(
            !full_pv
                .diagnostics
                .iter()
                .any(|d| d.code == "missing_safe_offline_summary")
        );

        let mut ledger = BTreeMap::new();
        let ap = apply_compiled_mounts_with_rollback(
            &paths,
            &bare,
            &mut reg,
            &mut ledger,
            Some("compact"),
            false,
            Language::ZhCn,
            3,
        )
        .0;
        assert_eq!(
            ap.diagnostics
                .iter()
                .filter(|d| d.code == "missing_safe_offline_summary")
                .count(),
            1
        );
    }

    #[test]
    fn rollback_applied_mounts_respects_external_changes() {
        let tmp = TempDir::new().unwrap();
        let created = tmp.path().join("created.md");
        let updated = tmp.path().join("updated.md");
        let tampered = tmp.path().join("tampered.md");
        fs::write(&created, "new-content").unwrap();
        fs::write(&updated, "new-content").unwrap();
        fs::write(&tampered, "someone-else").unwrap();

        let rollbacks = vec![
            AppliedMountRollback {
                target_path: created.clone(),
                written_hash: sha256_hex("new-content"),
                previous_content: None,
            },
            AppliedMountRollback {
                target_path: updated.clone(),
                written_hash: sha256_hex("new-content"),
                previous_content: Some("old-content".into()),
            },
            AppliedMountRollback {
                target_path: tampered.clone(),
                written_hash: sha256_hex("new-content"),
                previous_content: Some("old-content".into()),
            },
        ];
        rollback_applied_mounts(&rollbacks);
        assert!(!created.exists());
        assert_eq!(fs::read_to_string(&updated).unwrap(), "old-content");
        assert_eq!(fs::read_to_string(&tampered).unwrap(), "someone-else");
    }

    #[test]
    fn apply_and_persist_rolls_back_on_ledger_or_cfg_failure() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let def = base_def("tx-flow");
        let agents = BTreeSet::from([AgentId::ClaudeCode, AgentId::GeminiCli]);

        // 1) ledger 保存失败：新建文件、补登记 TOML 全部回滚，state.json 原样保留。
        let mut initial_ledger = OwnershipLedger::default();
        initial_ledger
            .managed_mcps
            .entry(AgentId::Codex)
            .or_default()
            .insert("keep-me".into());
        initial_ledger.save_unlocked(&paths).unwrap();
        let before_state = fs::read(paths.state_json_path()).unwrap();

        let err = apply_and_persist_with_hooks(
            &paths,
            &def,
            &agents,
            Some("compact"),
            false,
            Language::ZhCn,
            true,
            |p, d, _| save_workflow_definition(p, d),
            |_, _| bail!("simulated ledger save failure"),
            |p, c| c.save_unlocked(p),
        )
        .unwrap_err();
        assert!(err.to_string().contains("simulated ledger save failure"));
        assert_eq!(fs::read(paths.state_json_path()).unwrap(), before_state);
        assert!(!paths.preen_toml_path().exists());
        assert!(
            !paths
                .workflows_store_dir()
                .join(format!("{}.toml", def.id))
                .exists()
        );
        for agent in &agents {
            let target = expected_workflow_target_with_root(&paths, &def.id, *agent)
                .unwrap()
                .1;
            assert!(!target.exists(), "ledger 失败回滚后不应残留客户端入口");
        }

        // 2) cfg 保存失败：state.json 恢复原始字节，新建入口与 TOML 删除。
        let err2 = apply_and_persist_with_hooks(
            &paths,
            &def,
            &agents,
            Some("compact"),
            false,
            Language::ZhCn,
            true,
            |p, d, _| save_workflow_definition(p, d),
            |p, l| l.save_unlocked(p),
            |_, _| bail!("simulated cfg save failure"),
        )
        .unwrap_err();
        assert!(err2.to_string().contains("simulated cfg save failure"));
        assert_eq!(fs::read(paths.state_json_path()).unwrap(), before_state);
        assert!(!paths.preen_toml_path().exists());
        assert!(
            !paths
                .workflows_store_dir()
                .join(format!("{}.toml", def.id))
                .exists()
        );
        for agent in &agents {
            let target = expected_workflow_target_with_root(&paths, &def.id, *agent)
                .unwrap()
                .1;
            assert!(!target.exists());
        }

        // 3) 原先不存在 state.json 时 cfg 保存失败：删除新建的 state.json。
        let tmp2 = TempDir::new().unwrap();
        let paths2 = PreenPaths::for_root(tmp2.path());
        paths2.ensure_base_dirs().unwrap();
        assert!(
            apply_and_persist_with_hooks(
                &paths2,
                &def,
                &agents,
                Some("compact"),
                false,
                Language::ZhCn,
                true,
                |p, d, _| save_workflow_definition(p, d),
                |p, l| l.save_unlocked(p),
                |_, _| bail!("simulated cfg failure no prior state"),
            )
            .is_err()
        );
        assert!(!paths2.state_json_path().exists());
        assert!(!paths2.preen_toml_path().exists());

        // 4) Update 场景 cfg 保存失败：恢复原客户端文件内容与原 state.json 账本哈希。
        let first = apply_and_persist_compiled_mounts(
            &paths,
            &def,
            &agents,
            Some("compact"),
            false,
            Language::ZhCn,
            true,
        )
        .unwrap();
        assert!(first.data.iter().all(|i| i.action == MountAction::Create));
        let toml_path = paths.workflows_store_dir().join(format!("{}.toml", def.id));
        assert!(toml_path.is_file());
        let state_after_first = fs::read(paths.state_json_path()).unwrap();
        let mut old_bodies = BTreeMap::new();
        for agent in &agents {
            let target = expected_workflow_target_with_root(&paths, &def.id, *agent)
                .unwrap()
                .1;
            old_bodies.insert(*agent, fs::read_to_string(target).unwrap());
        }

        let mut updated_def = def.clone();
        updated_def.description = "updated description for tx update".into();
        let err4 = apply_and_persist_with_hooks(
            &paths,
            &updated_def,
            &agents,
            Some("compact"),
            false,
            Language::ZhCn,
            false,
            |p, d, _| save_workflow_definition(p, d),
            |p, l| l.save_unlocked(p),
            |_, _| bail!("cfg write failed after update"),
        )
        .unwrap_err();
        assert!(err4.to_string().contains("cfg write failed after update"));
        assert_eq!(
            fs::read(paths.state_json_path()).unwrap(),
            state_after_first
        );
        for agent in &agents {
            let target = expected_workflow_target_with_root(&paths, &def.id, *agent)
                .unwrap()
                .1;
            assert_eq!(fs::read_to_string(target).unwrap(), old_bodies[agent]);
        }

        // 5) 外部定义补登记冲突保护：已有同 ID 但不同 hash 的定义时拒绝且不写客户端文件。
        let mut conflict_def = base_def("tx-flow");
        conflict_def.description = "conflicting external definition".into();
        let before_clash = fs::read_to_string(
            expected_workflow_target_with_root(&paths, &def.id, AgentId::ClaudeCode)
                .unwrap()
                .1,
        )
        .unwrap();
        let clash = apply_and_persist_compiled_mounts(
            &paths,
            &conflict_def,
            &agents,
            Some("compact"),
            false,
            Language::ZhCn,
            true,
        );
        assert!(clash.is_err());
        assert_eq!(
            fs::read_to_string(
                expected_workflow_target_with_root(&paths, &def.id, AgentId::ClaudeCode)
                    .unwrap()
                    .1,
            )
            .unwrap(),
            before_clash
        );

        // 6) 回执中的失败项不得进入 agent_compile_modes 或 managed_workflows。
        let mut fail_reg = WorkflowRegistryEntry::default();
        fail_reg.agents.insert(AgentId::ClaudeCode);
        let mut fail_ledger = BTreeMap::new();
        let cl_target = expected_workflow_target_with_root(&paths, &def.id, AgentId::ClaudeCode)
            .unwrap()
            .1;
        fs::write(&cl_target, "EXTERNAL UNMANAGED").unwrap();
        let env = apply_compiled_mounts_with_rollback(
            &paths,
            &def,
            &mut fail_reg,
            &mut fail_ledger,
            Some("full"),
            false,
            Language::ZhCn,
            3,
        )
        .0;
        assert_eq!(env.completeness, Completeness::Partial);
        assert!(
            !fail_reg
                .agent_compile_modes
                .contains_key(&AgentId::ClaudeCode)
        );
        assert!(fail_ledger.is_empty());
    }

    #[test]
    fn compact_markdown_includes_client_task_placeholder() {
        let def = base_def("compact-token");
        let ir = build_compile_ir(&def, CompileLevel::Compact, Language::ZhCn);
        for (agent, token) in [
            (AgentId::ClaudeCode, "<task>"),
            (AgentId::Omp, "$ARGUMENTS"),
        ] {
            let c = render_adapter(&ir, agent, None).unwrap().content;
            assert!(c.contains(token), "{agent:?} 缺少 {token}");
            assert!(!c.contains("state.json"));
        }
        for agent in [AgentId::Cline, AgentId::Windsurf] {
            let c = render_adapter(&ir, agent, None).unwrap().content;
            assert!(c.contains("<user-task>"), "{agent:?} 缺少 <user-task>");
        }
        let gem = render_adapter(&ir, AgentId::GeminiCli, None)
            .unwrap()
            .content;
        let parsed: toml::Value = toml::from_str(&gem).unwrap();
        assert!(parsed["prompt"].as_str().unwrap().contains("{{args}}"));
    }

    #[test]
    fn apply_external_refuses_corrupt_existing_toml() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let def = base_def("corrupt-existing");
        let store_dir = paths.workflows_store_dir();
        fs::create_dir_all(&store_dir).unwrap();
        let toml_path = store_dir.join(format!("{}.toml", def.id));
        let corrupt = b"[[[ broken toml ===\x00\xff raw";
        fs::write(&toml_path, corrupt.as_slice()).unwrap();

        let agents = BTreeSet::from([AgentId::ClaudeCode]);
        let err = apply_and_persist_compiled_mounts(
            &paths,
            &def,
            &agents,
            Some("compact"),
            false,
            Language::ZhCn,
            true,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("拒绝覆盖") || err.to_string().contains("无法验证"),
            "{err:#}"
        );
        assert_eq!(fs::read(&toml_path).unwrap(), corrupt.as_slice());
        let target = expected_workflow_target_with_root(&paths, &def.id, AgentId::ClaudeCode)
            .unwrap()
            .1;
        assert!(!target.exists(), "已有损坏 TOML 时不应产生客户端挂载");
        assert!(
            fs::read_dir(&store_dir).unwrap().count() == 1,
            "不得遗留临时 TOML 文件"
        );
    }

    #[test]
    fn apply_by_id_reads_fresh_definition_and_default_agents_under_lock() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let mut def_v1 = base_def("by-id-fresh");
        def_v1.description = "v1 description".into();
        save_workflow_definition(&paths, &def_v1).unwrap();

        let mut cfg = PreenConfig::load_or_default(&paths).unwrap();
        let mut entry = WorkflowRegistryEntry::default();
        entry.agents.insert(AgentId::GeminiCli);
        cfg.workflows.insert(def_v1.id.clone(), entry);
        cfg.save_unlocked(&paths).unwrap();

        // 模拟在调用方旧快照之后、获取排他锁之前 `flow set` 更新了定义并收缩默认客户端为 Codex。
        let mut def_v2 = def_v1.clone();
        def_v2.description = "v2 fresh locked description".into();
        save_workflow_definition(&paths, &def_v2).unwrap();
        let mut cfg2 = PreenConfig::load_or_default(&paths).unwrap();
        let mut entry2 = WorkflowRegistryEntry::default();
        entry2.agents.insert(AgentId::Codex);
        cfg2.workflows.insert(def_v2.id.clone(), entry2);
        cfg2.save_unlocked(&paths).unwrap();

        let env = apply_and_persist_compiled_mounts_from_source(
            &paths,
            MountDefinitionSource::ById { id: &def_v2.id },
            None,
            Some("compact"),
            false,
            Language::ZhCn,
        )
        .unwrap();
        assert_eq!(env.data.len(), 1);
        assert_eq!(env.data[0].agent, AgentId::Codex);
        let codex_target = expected_workflow_target_with_root(&paths, &def_v2.id, AgentId::Codex)
            .unwrap()
            .1;
        let body = fs::read_to_string(&codex_target).unwrap();
        assert_eq!(sha256_hex(&body), env.data[0].new_hash.clone().unwrap());
        assert_ne!(body, "");
        let expected_ir = build_compile_ir(&def_v2, CompileLevel::Compact, Language::ZhCn);
        let expected_body = render_adapter(&expected_ir, AgentId::Codex, None)
            .unwrap()
            .content;
        assert_eq!(body, expected_body);
        let claude_target =
            expected_workflow_target_with_root(&paths, &def_v2.id, AgentId::ClaudeCode)
                .unwrap()
                .1;
        assert!(!claude_target.exists());

        // 无默认客户端或定义已被并发删除时 fail-closed。
        let mut cfg3 = PreenConfig::load_or_default(&paths).unwrap();
        cfg3.workflows.get_mut(&def_v2.id).unwrap().agents.clear();
        cfg3.save_unlocked(&paths).unwrap();
        let err_empty = apply_and_persist_compiled_mounts_from_source(
            &paths,
            MountDefinitionSource::ById { id: &def_v2.id },
            None,
            Some("compact"),
            false,
            Language::ZhCn,
        )
        .unwrap_err();
        assert!(err_empty.to_string().contains("没有已启用"));

        fs::remove_file(workflow_toml_path(&paths, &def_v2.id, None)).unwrap();
        let err_deleted = apply_and_persist_compiled_mounts_from_source(
            &paths,
            MountDefinitionSource::ById { id: &def_v2.id },
            Some(&BTreeSet::from([AgentId::Codex])),
            Some("compact"),
            false,
            Language::ZhCn,
        )
        .unwrap_err();
        assert!(err_deleted.to_string().contains("锁内读取工作流"));
    }

    #[test]
    fn apply_and_persist_reports_rollback_errors_and_restores_state_atomically() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let mut initial_ledger = OwnershipLedger::default();
        initial_ledger
            .managed_mcps
            .entry(AgentId::Codex)
            .or_default()
            .insert("orig".into());
        initial_ledger.save_unlocked(&paths).unwrap();
        let before_state = fs::read(paths.state_json_path()).unwrap();

        let def = base_def("rb-fail-report");
        let agents = BTreeSet::from([AgentId::ClaudeCode, AgentId::GeminiCli]);
        let cl_target = expected_workflow_target_with_root(&paths, &def.id, AgentId::ClaudeCode)
            .unwrap()
            .1;
        let gm_target = expected_workflow_target_with_root(&paths, &def.id, AgentId::GeminiCli)
            .unwrap()
            .1;
        let cl_for_hook = cl_target.clone();

        let err = apply_and_persist_with_hooks(
            &paths,
            &def,
            &agents,
            Some("compact"),
            false,
            Language::ZhCn,
            true,
            |p, d, entry| {
                save_workflow_definition_noclobber_with_entry(p, d, entry).map(|(path, _)| path)
            },
            |p, l| l.save_unlocked(p),
            move |_, _| {
                // 在 cfg 落盘失败前模拟外部进程篡改已写入的挂载文件，使回滚校验失败。
                fs::write(&cl_for_hook, "EXTERNAL TAMPER AFTER WRITE").unwrap();
                bail!("simulated cfg failure with tampered mount")
            },
        )
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("simulated cfg failure with tampered mount"),
            "{msg}"
        );
        assert!(msg.contains("回滚异常"), "回滚失败不得被吞掉：{msg}");
        assert!(msg.contains(&cl_target.display().to_string()), "{msg}");
        assert_eq!(
            fs::read(paths.state_json_path()).unwrap(),
            before_state,
            "state.json 必须原子恢复原字节"
        );
        assert_eq!(
            fs::read_to_string(&cl_target).unwrap(),
            "EXTERNAL TAMPER AFTER WRITE"
        );
        assert!(!gm_target.exists(), "未篡改的挂载仍应回滚清理");
        assert!(
            !paths
                .workflows_store_dir()
                .join(format!("{}.toml", def.id))
                .exists()
        );
        assert!(!paths.preen_toml_path().exists());
    }

    #[test]
    fn apply_external_custom_registry_file_path_consistent() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let def = base_def("custom-demo");
        let mut entry = WorkflowRegistryEntry {
            file: Some("renamed.toml".into()),
            ..Default::default()
        };
        entry.agents.insert(AgentId::ClaudeCode);
        let mut cfg = PreenConfig::load_or_default(&paths).unwrap();
        cfg.workflows.insert(def.id.clone(), entry);
        cfg.save_unlocked(&paths).unwrap();
        let store = paths.workflows_store_dir();

        let env = apply_and_persist_compiled_mounts_from_source(
            &paths,
            MountDefinitionSource::External { def: &def },
            None,
            Some("compact"),
            false,
            Language::ZhCn,
        )
        .unwrap();
        assert_eq!(env.data.len(), 1);
        assert!(store.join("renamed.toml").is_file());
        assert!(!store.join("custom-demo.toml").exists());
        let cfg_after = PreenConfig::load_or_default(&paths).unwrap();
        let loaded =
            load_workflow_definition(&paths, &def.id, cfg_after.workflows.get(&def.id)).unwrap();
        assert_eq!(loaded.definition_hash(), def.definition_hash());

        // 自定义路径已存在但损坏时拒绝覆盖，原字节不变。
        let tmp2 = TempDir::new().unwrap();
        let paths2 = PreenPaths::for_root(tmp2.path());
        paths2.ensure_base_dirs().unwrap();
        let mut cfg2 = PreenConfig::load_or_default(&paths2).unwrap();
        let mut entry2 = WorkflowRegistryEntry {
            file: Some("renamed.toml".into()),
            ..Default::default()
        };
        entry2.agents.insert(AgentId::ClaudeCode);
        cfg2.workflows.insert(def.id.clone(), entry2);
        cfg2.save_unlocked(&paths2).unwrap();
        let custom_path = paths2.workflows_store_dir().join("renamed.toml");
        fs::write(&custom_path, b"not valid = [toml").unwrap();
        let err = apply_and_persist_compiled_mounts_from_source(
            &paths2,
            MountDefinitionSource::External { def: &def },
            None,
            Some("compact"),
            false,
            Language::ZhCn,
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("拒绝覆盖"), "{err:#}");
        assert_eq!(fs::read(&custom_path).unwrap(), b"not valid = [toml");
        assert!(
            !paths2
                .workflows_store_dir()
                .join("custom-demo.toml")
                .exists()
        );
    }

    #[test]
    fn budget_zero_full_tokens_returns_none_reduction_pct() {
        let measurement = TokenizerMeasurement {
            name: "fixture".into(),
            version: "1".into(),
            arg_substitution_note: "test".into(),
            count_boundary_note: "test".into(),
            l0_tokens: 1,
            full_tokens: 0,
        };
        let mut diagnostics = Vec::new();
        let report = build_budget_report(
            "a",
            "b",
            100,
            50.0,
            Some(&measurement),
            None,
            &mut diagnostics,
        );
        assert_eq!(report.reduction_pct, None);
        assert_eq!(report.meets_reduction_target, None);
        assert_eq!(report.within_token_budget, Some(true));
        assert!(!report.billing_savings_claimed);
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"invalid_full_token_baseline"), "{codes:?}");
        assert!(!codes.contains(&"l0_reduction_below_target"), "{codes:?}");
    }
}
