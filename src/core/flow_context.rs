//! 主控（Host）与 Worker 分离提示词的纯领域构建与只读/非破坏导出能力。
//! 仅产出旁路建议与上下文包；不执行业务命令，不含任何许可或审批语义字段。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::core::flow_tasks::{AdvisoryEnvelope, Completeness, Diagnostic};
use crate::core::workflow::{WorkflowDefinition, WorkflowStageKind};
use crate::platform::{acquire_exclusive_file_lock, is_link_or_junction, validate_safe_slug};

pub const FLOW_CONTEXT_TEMPLATE_VERSION: &str = "context-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextAudience {
    Host,
    Worker,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionDepth {
    Brief,
    Guided,
    #[default]
    Detailed,
}

impl InstructionDepth {
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "brief" => Some(Self::Brief),
            "guided" => Some(Self::Guided),
            "detailed" => Some(Self::Detailed),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Brief => "brief",
            Self::Guided => "guided",
            Self::Detailed => "detailed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBranchRef {
    pub match_file: String,
    pub match_pattern: String,
    pub goto: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostContext {
    pub workflow_id: String,
    pub definition_hash: String,
    pub template_version: String,
    pub audience: ContextAudience,
    pub stage_id: String,
    pub stage_title: String,
    pub stage_kind: WorkflowStageKind,
    pub visit: u32,
    pub legacy_definition: bool,
    pub host_protocol: Option<String>,
    pub stage_summary: Option<String>,
    pub host_instruction: String,
    pub required_inputs: Vec<String>,
    pub expected_outputs: Vec<String>,
    pub transitions: Vec<ContextBranchRef>,
    pub next_stage: Option<String>,
    pub rendered_markdown: String,
    pub cache_key: String,
    pub missing_variables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudgetAdvice {
    pub estimated_input_tokens: usize,
    pub estimator: String,
    pub max_input_tokens: usize,
    pub reserve_tokens: usize,
    pub available_input_tokens: usize,
    pub over_budget: bool,
    pub trim_order: Vec<String>,
    pub suggest_split_task: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerContext {
    pub workflow_id: String,
    pub definition_hash: String,
    pub template_version: String,
    pub audience: ContextAudience,
    pub stage_id: String,
    pub stage_title: String,
    pub visit: u32,
    pub legacy_definition: bool,
    pub task_id: Option<String>,
    pub attempt: Option<u32>,
    pub model: Option<String>,
    pub depth: InstructionDepth,
    pub worker_template: String,
    pub task_brief: Option<String>,
    pub contract_refs: Vec<String>,
    pub input_snippets: BTreeMap<String, String>,
    pub allowed_write: Vec<String>,
    pub allowed_create: Vec<String>,
    pub forbidden_write: Vec<String>,
    pub acceptance_criteria: Vec<String>,
    pub retry_reason: Option<String>,
    pub previous_brief_ref: Option<String>,
    pub rendered_markdown: String,
    pub cache_key: String,
    pub missing_variables: Vec<String>,
    pub depth_gaps: Vec<String>,
    pub planning_capability_warning: Option<String>,
    pub budget_advice: Option<ContextBudgetAdvice>,
}

#[derive(Debug, Clone)]
pub struct HostContextRequest<'a> {
    pub task: Option<&'a str>,
    pub slug: Option<&'a str>,
    pub visit: u32,
}

impl Default for HostContextRequest<'_> {
    fn default() -> Self {
        Self {
            task: None,
            slug: None,
            visit: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkerContextRequest<'a> {
    pub task: Option<&'a str>,
    pub slug: Option<&'a str>,
    pub visit: u32,
    pub task_id: Option<&'a str>,
    pub attempt: Option<u32>,
    pub model: Option<&'a str>,
    pub depth: InstructionDepth,
    pub task_brief: Option<&'a str>,
    pub contract_refs: &'a [String],
    pub input_snippets: &'a BTreeMap<String, String>,
    pub allowed_write: &'a [String],
    pub allowed_create: &'a [String],
    pub forbidden_write: &'a [String],
    pub acceptance_criteria: &'a [String],
    pub retry_reason: Option<&'a str>,
    pub previous_brief_ref: Option<&'a str>,
    pub max_input_tokens: Option<usize>,
    pub reserve_tokens: Option<usize>,
    pub planning_unknown: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportStatus {
    Written,
    Unchanged,
    Updated,
    ManualEditPreserved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptExportResult {
    pub status: ExportStatus,
    pub path: PathBuf,
    pub meta_path: PathBuf,
    pub content_hash: String,
    pub previous_hash: Option<String>,
    pub cache_key: String,
    pub alternate_path: Option<PathBuf>,
    pub diff: Option<String>,
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    format!("{:x}", h.finalize())
}

fn sha256_hex_str(text: &str) -> String {
    sha256_hex_bytes(text.as_bytes())
}

fn diag(code: &str, scope: impl Into<String>, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        scope: scope.into(),
        message: message.into(),
        suggestion: None,
    }
}

/// Single-pass placeholder interpolation. Never rescans replacement text.
fn interpolate_once(
    template: &str,
    slug: Option<&str>,
    task: Option<&str>,
) -> (String, BTreeSet<String>) {
    let mut out = String::with_capacity(template.len());
    let mut missing = BTreeSet::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        let Some(close) = after_open.find("}}") else {
            out.push_str(&rest[open..]);
            missing.insert("unclosed_placeholder".to_string());
            return (out, missing);
        };
        let token = &after_open[..close];
        let literal = &rest[open..open + 2 + close + 2];
        match token.trim() {
            "task" => {
                if let Some(v) = task {
                    out.push_str(v);
                } else {
                    out.push_str(literal);
                    missing.insert("task".to_string());
                }
            }
            "slug" | "feature_slug" => {
                if let Some(v) = slug {
                    out.push_str(v);
                } else {
                    out.push_str(literal);
                    missing.insert(token.trim().to_string());
                }
            }
            other => {
                out.push_str(literal);
                missing.insert(
                    if other.is_empty() {
                        "empty_placeholder"
                    } else {
                        other
                    }
                    .to_string(),
                );
            }
        }
        rest = &after_open[close + 2..];
    }
    out.push_str(rest);
    (out, missing)
}

fn missing_variable_diags(missing: &BTreeSet<String>) -> Vec<Diagnostic> {
    missing
        .iter()
        .map(|name| {
            diag(
                "missing_variable",
                name.clone(),
                format!("模板变量 `{name}` 缺失或未知，已保留原占位符"),
            )
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn compute_cache_key(
    audience: ContextAudience,
    definition_hash: &str,
    stage_id: &str,
    visit: u32,
    task_id: Option<&str>,
    attempt: Option<u32>,
    model: Option<&str>,
    depth: Option<InstructionDepth>,
    input_contracts_hash: &str,
) -> String {
    let audience_str = match audience {
        ContextAudience::Host => "host",
        ContextAudience::Worker => "worker",
    };
    let payload = json!({
        "audience": audience_str,
        "definition_hash": definition_hash,
        "template_version": FLOW_CONTEXT_TEMPLATE_VERSION,
        "stage_id": stage_id,
        "visit": visit,
        "task_id": task_id,
        "attempt": attempt,
        "model": model,
        "depth": depth.map(InstructionDepth::as_str),
        "input_contracts_hash": input_contracts_hash,
    });
    sha256_hex_str(&payload.to_string())
}

fn push_list_section(out: &mut String, title: &str, items: &[String]) {
    if !items.is_empty() {
        out.push_str(&format!("\n## {title}\n"));
        for item in items {
            out.push_str(&format!("- {item}\n"));
        }
    }
}

pub fn build_host_context(
    def: &WorkflowDefinition,
    stage_id: &str,
    req: &HostContextRequest<'_>,
) -> Result<AdvisoryEnvelope<HostContext>> {
    if req.visit == 0 {
        bail!("visit 必须 >= 1");
    }
    let stage = def
        .stages
        .iter()
        .find(|st| st.id == stage_id)
        .with_context(|| format!("工作流 `{}` 不存在阶段 `{stage_id}`", def.id))?;
    let legacy_definition = !def.is_split_prompt_definition();
    let mut completeness = Completeness::Complete;
    let mut diagnostics = Vec::new();

    let host_raw = stage
        .host_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if host_raw.is_none() && def.is_split_prompt_definition() {
        diagnostics.push(diag(
            "host_instruction_fallback",
            stage_id.to_string(),
            "新定义阶段缺少 host_instruction，已回退到 stage.instruction",
        ));
        completeness = Completeness::Partial;
    }
    let template = host_raw.unwrap_or(&stage.instruction);
    let (instruction, missing) = interpolate_once(template, req.slug, req.task);
    if !missing.is_empty() {
        completeness = Completeness::Partial;
        diagnostics.extend(missing_variable_diags(&missing));
    }
    let mut rendered = String::from("# Host Stage Context\n");
    if let Some(protocol) = def
        .host_protocol
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        rendered.push_str(&format!("\n## Host Protocol\n{protocol}\n"));
    }
    if let Some(summary) = stage.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        rendered.push_str(&format!("\n## Summary\n{summary}\n"));
    }
    rendered.push_str(&format!("\n## Instruction\n{instruction}\n"));
    if !stage.inputs.is_empty() {
        push_list_section(&mut rendered, "Required Inputs", &stage.inputs);
    }
    if !stage.outputs.is_empty() {
        push_list_section(&mut rendered, "Expected Outputs", &stage.outputs);
    }
    if !stage.transitions.is_empty() || stage.next_stage.is_some() {
        let mut branches = stage
            .transitions
            .iter()
            .map(|t| {
                format!(
                    "`{}` matching `{}` -> `{}`",
                    t.match_file, t.match_pattern, t.goto
                )
            })
            .collect::<Vec<_>>();
        if let Some(next) = stage.next_stage.as_deref() {
            branches.push(format!("default next_stage -> `{next}`"));
        }
        push_list_section(&mut rendered, "Branches", &branches);
    }

    let definition_hash = def.definition_hash();
    let contracts_hash = sha256_hex_str(
        &json!({
            "task": req.task,
            "slug": req.slug,
            "instruction": template,
            "inputs": stage.inputs,
            "outputs": stage.outputs,
        })
        .to_string(),
    );
    let cache_key = compute_cache_key(
        ContextAudience::Host,
        &definition_hash,
        stage_id,
        req.visit,
        None,
        None,
        None,
        None,
        &contracts_hash,
    );

    Ok(AdvisoryEnvelope::new(
        HostContext {
            workflow_id: def.id.clone(),
            definition_hash,
            template_version: FLOW_CONTEXT_TEMPLATE_VERSION.to_string(),
            audience: ContextAudience::Host,
            stage_id: stage.id.clone(),
            stage_title: stage.title.clone(),
            stage_kind: stage.kind,
            visit: req.visit,
            legacy_definition,
            host_protocol: def.host_protocol.clone(),
            stage_summary: stage.summary.clone(),
            host_instruction: instruction,
            required_inputs: stage.inputs.clone(),
            expected_outputs: stage.outputs.clone(),
            transitions: stage
                .transitions
                .iter()
                .map(|t| ContextBranchRef {
                    match_file: t.match_file.clone(),
                    match_pattern: t.match_pattern.clone(),
                    goto: t.goto.clone(),
                })
                .collect(),
            next_stage: stage.next_stage.clone(),
            rendered_markdown: rendered,
            cache_key,
            missing_variables: missing.into_iter().collect(),
        },
        completeness,
        diagnostics,
    ))
}

pub fn build_worker_context(
    def: &WorkflowDefinition,
    stage_id: &str,
    req: &WorkerContextRequest<'_>,
) -> Result<AdvisoryEnvelope<WorkerContext>> {
    if req.visit == 0 {
        bail!("visit 必须 >= 1");
    }
    if matches!(req.attempt, Some(0)) {
        bail!("attempt 必须 >= 1");
    }
    let stage = def
        .stages
        .iter()
        .find(|st| st.id == stage_id)
        .with_context(|| format!("工作流 `{}` 不存在阶段 `{stage_id}`", def.id))?;
    let legacy_definition = !def.is_split_prompt_definition();
    let mut completeness = Completeness::Complete;
    let mut diagnostics = Vec::new();

    let worker_raw = stage
        .worker_instruction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let template = match (legacy_definition, worker_raw) {
        (true, _) => {
            diagnostics.push(diag(
                "legacy_mixed_instruction",
                stage_id.to_string(),
                "旧定义 instruction 为主控混合提示词，不转发给 Worker",
            ));
            completeness = Completeness::Partial;
            worker_raw.unwrap_or("")
        }
        (false, Some(raw)) => raw,
        (false, None) => {
            diagnostics.push(diag(
                "missing_worker_instruction",
                stage_id.to_string(),
                "新定义阶段缺少 worker_instruction",
            ));
            completeness = Completeness::Partial;
            ""
        }
    };
    let (worker_template, missing) = interpolate_once(template, req.slug, req.task);
    if !missing.is_empty() {
        completeness = Completeness::Partial;
        diagnostics.extend(missing_variable_diags(&missing));
    }

    // Data blocks are concatenated literally and never passed through interpolate_once.
    let mut rendered = String::from("# Worker Context\n");
    rendered.push_str(&format!("\n## Stage\n{} ({})\n", stage.title, stage.id));
    if !worker_template.is_empty() {
        rendered.push_str(&format!("\n## Worker Instruction\n{worker_template}\n"));
    }
    if let Some(brief) = req.task_brief.filter(|s| !s.trim().is_empty()) {
        rendered.push_str(&format!("\n## Task Brief\n{brief}\n"));
    }
    push_list_section(&mut rendered, "Contract Refs", req.contract_refs);
    if !req.input_snippets.is_empty() {
        rendered.push_str("\n## Input Snippets\n");
        for (key, value) in req.input_snippets {
            rendered.push_str(&format!("### {key}\n```\n{value}\n```\n"));
        }
    }
    push_list_section(&mut rendered, "Allowed Write", req.allowed_write);
    push_list_section(&mut rendered, "Allowed Create", req.allowed_create);
    push_list_section(&mut rendered, "Forbidden Write", req.forbidden_write);
    push_list_section(
        &mut rendered,
        "Acceptance Criteria",
        req.acceptance_criteria,
    );
    if let Some(reason) = req.retry_reason.filter(|s| !s.trim().is_empty()) {
        rendered.push_str(&format!("\n## Retry Reason\n{reason}\n"));
    }
    if let Some(prev) = req.previous_brief_ref.filter(|s| !s.trim().is_empty()) {
        rendered.push_str(&format!("\n## Previous Brief Ref\n{prev}\n"));
    }

    let mut depth_gaps = Vec::new();
    let brief_missing =
        req.task_brief.map(str::trim).unwrap_or("").is_empty() && worker_template.trim().is_empty();
    if brief_missing {
        depth_gaps.push("缺少 task_brief 或 worker_template，请补充目标简报".to_string());
    }
    if req.acceptance_criteria.is_empty() {
        depth_gaps.push("缺少 acceptance_criteria，请补充验收标准".to_string());
    }
    if matches!(
        req.depth,
        InstructionDepth::Guided | InstructionDepth::Detailed
    ) && req.contract_refs.is_empty()
        && req.input_snippets.is_empty()
    {
        depth_gaps
            .push("缺少 contract_refs 与 input_snippets，建议补充关键入口或契约引用".to_string());
    }
    if req.depth == InstructionDepth::Detailed {
        if req.allowed_write.is_empty() && req.allowed_create.is_empty() {
            depth_gaps
                .push("缺少 allowed_write / allowed_create，建议明确允许写入范围".to_string());
        }
        if req.forbidden_write.is_empty() {
            depth_gaps.push("缺少 forbidden_write，建议明确禁止修改范围".to_string());
        }
        let clue_haystack = format!(
            "{}\n{}\n{}",
            req.task_brief.unwrap_or(""),
            worker_template,
            req.acceptance_criteria.join("\n")
        )
        .to_ascii_lowercase();
        let clue_tokens = ["test", "verify", "验证", "测试", "回报", "report", "cargo"];
        if !clue_tokens.iter().any(|kw| clue_haystack.contains(kw)) {
            depth_gaps
                .push("目标与验收中未见验证或回报线索，建议补充自测命令或汇报要求".to_string());
        }
    }

    let planning_capability_warning = if req.planning_unknown {
        diagnostics.push(diag(
            "planning_capability_unknown",
            stage_id.to_string(),
            "目标 Worker 的规划能力未知，请确认其可独立理解任务上下文",
        ));
        Some(
            "目标 Worker 的规划/自主拆解能力未知，建议提供 Guided 或 Detailed 级上下文".to_string(),
        )
    } else {
        None
    };

    let mut budget_advice = None;
    if let Some(max_input_tokens) = req.max_input_tokens {
        let reserve_tokens = req.reserve_tokens.unwrap_or(0);
        let available_input_tokens = max_input_tokens.saturating_sub(reserve_tokens);
        let estimated_input_tokens = rendered.chars().count().div_ceil(4);
        let over_budget = estimated_input_tokens > available_input_tokens;
        let mut trim_order = Vec::new();
        let mut suggest_split_task = false;
        if over_budget {
            trim_order = vec![
                "优先删除无关历史对话、重试日志噪音与冗余背景说明".to_string(),
                "裁剪非关键 input_snippets 与冗余输入片段，保留必要证据".to_string(),
                "保留目标、读写/禁止约束、验收、契约引用与风险/重试证据；若仍超限则建议拆分任务"
                    .to_string(),
            ];
            let core_text = format!(
                "{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
                req.task_brief.unwrap_or(""),
                worker_template,
                req.acceptance_criteria.join("\n"),
                req.allowed_write.join("\n"),
                req.allowed_create.join("\n"),
                req.forbidden_write.join("\n"),
                req.contract_refs.join("\n"),
                req.retry_reason.unwrap_or(""),
                req.previous_brief_ref.unwrap_or("")
            );
            suggest_split_task = core_text.chars().count().div_ceil(4) > available_input_tokens;
            diagnostics.push(diag(
                "context_over_budget",
                stage_id.to_string(),
                if suggest_split_task {
                    format!("估算输入 {estimated_input_tokens} tokens 超预算且核心段仍超限，建议拆分任务")
                } else {
                    format!("估算输入 {estimated_input_tokens} tokens 超预算，建议按顺序裁剪上下文")
                },
            ));
        }
        budget_advice = Some(ContextBudgetAdvice {
            estimated_input_tokens,
            estimator: "heuristic_chars_div_4".to_string(),
            max_input_tokens,
            reserve_tokens,
            available_input_tokens,
            over_budget,
            trim_order,
            suggest_split_task,
        });
    }

    let definition_hash = def.definition_hash();
    let input_contracts_hash = sha256_hex_bytes(&serde_json::to_vec(&json!({
        "task": req.task,
        "slug": req.slug,
        "worker_template": template,
        "task_brief": req.task_brief,
        "contract_refs": req.contract_refs,
        "input_snippets": req.input_snippets,
        "allowed_write": req.allowed_write,
        "allowed_create": req.allowed_create,
        "forbidden_write": req.forbidden_write,
        "acceptance_criteria": req.acceptance_criteria,
        "retry_reason": req.retry_reason,
        "previous_brief_ref": req.previous_brief_ref,
    }))?);
    let cache_key = compute_cache_key(
        ContextAudience::Worker,
        &definition_hash,
        stage_id,
        req.visit,
        req.task_id,
        req.attempt,
        req.model,
        Some(req.depth),
        &input_contracts_hash,
    );

    Ok(AdvisoryEnvelope::new(
        WorkerContext {
            workflow_id: def.id.clone(),
            definition_hash,
            template_version: FLOW_CONTEXT_TEMPLATE_VERSION.to_string(),
            audience: ContextAudience::Worker,
            stage_id: stage.id.clone(),
            stage_title: stage.title.clone(),
            visit: req.visit,
            legacy_definition,
            task_id: req.task_id.map(str::to_string),
            attempt: req.attempt,
            model: req.model.map(str::to_string),
            depth: req.depth,
            worker_template,
            task_brief: req.task_brief.map(str::to_string),
            contract_refs: req.contract_refs.to_vec(),
            input_snippets: req.input_snippets.clone(),
            allowed_write: req.allowed_write.to_vec(),
            allowed_create: req.allowed_create.to_vec(),
            forbidden_write: req.forbidden_write.to_vec(),
            acceptance_criteria: req.acceptance_criteria.to_vec(),
            retry_reason: req.retry_reason.map(str::to_string),
            previous_brief_ref: req.previous_brief_ref.map(str::to_string),
            rendered_markdown: rendered,
            cache_key,
            missing_variables: missing.into_iter().collect(),
            depth_gaps,
            planning_capability_warning,
            budget_advice,
        },
        completeness,
        diagnostics,
    ))
}

#[cfg(unix)]
type DirIdentity = (u64, u64);
#[cfg(not(unix))]
type DirIdentity = u8;

fn dir_identity(meta: &fs::Metadata) -> DirIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

fn ensure_plain_file(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_link_or_junction(&meta) || !meta.file_type().is_file() {
                bail!("拒绝非普通文件或符号链接：{}", path.display());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() > 1 {
                    bail!("拒绝具有多个硬链接别名的文件：{}", path.display());
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("检查文件失败：{}", path.display())),
    }
    Ok(())
}

fn ensure_plain_file_with_self_alias_cleanup(attempt_dir: &Path, path: &Path) -> Result<()> {
    #[cfg(not(unix))]
    let _ = attempt_dir;
    ensure_plain_file_metadata_basic(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(|| format!("检查文件失败：{}", path.display())),
        };
        if meta.nlink() <= 1 {
            return Ok(());
        }
        let target_id = (meta.dev(), meta.ino());
        let expected_extra = meta.nlink() - 1;
        let mut aliases = Vec::new();
        for entry in fs::read_dir(attempt_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.starts_with(".preen-ctx-") {
                continue;
            }
            let alias_path = entry.path();
            if alias_path == path {
                continue;
            }
            if let Ok(m) = fs::symlink_metadata(&alias_path)
                && m.file_type().is_file()
                && !is_link_or_junction(&m)
                && (m.dev(), m.ino()) == target_id
            {
                aliases.push(alias_path);
            }
        }
        if aliases.len() as u64 != expected_extra {
            bail!("拒绝具有多个硬链接别名的文件：{}", path.display());
        }
        for alias in aliases {
            fs::remove_file(alias)?;
        }
        let after = fs::symlink_metadata(path)?;
        if after.nlink() != 1 {
            bail!("拒绝具有多个硬链接别名的文件：{}", path.display());
        }
    }
    Ok(())
}

fn ensure_plain_file_metadata_basic(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_link_or_junction(&meta) || !meta.file_type().is_file() {
                bail!("拒绝非普通文件或符号链接：{}", path.display());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("检查文件失败：{}", path.display())),
    }
    Ok(())
}

fn ensure_safe_dir_segment(canonical_root: &Path, current: &mut PathBuf, name: &str) -> Result<()> {
    current.push(name);
    match fs::symlink_metadata(&*current) {
        Ok(meta) => {
            if is_link_or_junction(&meta) || !meta.is_dir() {
                bail!("目录段不是普通目录或为符号链接：{}", current.display());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match fs::create_dir(&*current) {
            Ok(()) => {}
            Err(ce) if ce.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(&*current)?;
                if is_link_or_junction(&meta) || !meta.is_dir() {
                    bail!("目录段不是普通目录或为符号链接：{}", current.display());
                }
            }
            Err(ce) => {
                return Err(ce).with_context(|| format!("创建目录失败：{}", current.display()));
            }
        },
        Err(e) => return Err(e).with_context(|| format!("检查目录失败：{}", current.display())),
    }
    let canon = current.canonicalize()?;
    if !canon.starts_with(canonical_root) || canon == canonical_root {
        bail!("目录逃逸出 artifact_root：{}", current.display());
    }
    Ok(())
}

fn verify_attempt_dir(
    canonical_root: &Path,
    raw_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
) -> Result<()> {
    let root_meta = fs::symlink_metadata(raw_root)
        .with_context(|| format!("导出根目录不存在：{}", raw_root.display()))?;
    if is_link_or_junction(&root_meta) || !root_meta.is_dir() {
        bail!("导出目录在并发期间被替换或重定向");
    }
    if raw_root.canonicalize()? != canonical_root {
        bail!("导出目录在并发期间被替换或重定向");
    }
    let mut current = raw_root.to_path_buf();
    for seg in [
        "workers".to_string(),
        task_id.to_string(),
        attempt.to_string(),
    ] {
        current.push(seg);
        let meta = fs::symlink_metadata(&current)
            .with_context(|| format!("导出目录段不存在：{}", current.display()))?;
        if is_link_or_junction(&meta) || !meta.is_dir() {
            bail!("导出目录在并发期间被替换或重定向");
        }
        let canon = current.canonicalize()?;
        if !canon.starts_with(canonical_root) || canon == canonical_root {
            bail!("目录逃逸出 artifact_root：{}", current.display());
        }
    }
    let meta = fs::symlink_metadata(&current)?;
    if dir_identity(&meta) != expected_dir_id {
        bail!("导出目录在并发期间被替换或重定向");
    }
    Ok(())
}

fn normalize_root_for_symlink_check(raw: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for (idx, comp) in raw.components().enumerate() {
        if idx > 0 && matches!(comp, Component::CurDir) {
            continue;
        }
        out.push(comp.as_os_str());
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn stage_temp_file(attempt_dir: &Path, content: &str) -> Result<NamedTempFile> {
    let mut tmp = tempfile::Builder::new()
        .prefix(".preen-ctx-")
        .tempfile_in(attempt_dir)
        .with_context(|| format!("创建临时文件失败：{}", attempt_dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(content.as_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .with_context(|| format!("写入临时文件失败：{}", attempt_dir.display()))?;
    Ok(tmp)
}

enum PublishOutcome {
    Published,
    AlreadyExists,
}

#[allow(clippy::too_many_arguments)]
fn publish_no_overwrite(
    attempt_dir: &Path,
    canonical_root: &Path,
    normalized_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    target_name: &str,
    content: &str,
) -> Result<PublishOutcome> {
    let target_path = attempt_dir.join(target_name);
    let tmp = stage_temp_file(attempt_dir, content)?;
    if let Ok(meta) = fs::symlink_metadata(&target_path)
        && (is_link_or_junction(&meta) || !meta.is_file())
    {
        bail!("目标文件为符号链接或非普通文件：{}", target_path.display());
    }
    verify_attempt_dir(
        canonical_root,
        normalized_root,
        task_id,
        attempt,
        expected_dir_id,
    )?;

    match tmp.persist_noclobber(&target_path) {
        Ok(_) => Ok(PublishOutcome::Published),
        Err(pe) if pe.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(&target_path)
                .with_context(|| format!("复查目标文件失败：{}", target_path.display()))?;
            if is_link_or_junction(&meta) || !meta.is_file() {
                bail!("目标文件为符号链接或非普通文件：{}", target_path.display());
            }
            drop(pe);
            Ok(PublishOutcome::AlreadyExists)
        }
        Err(pe) => {
            Err(pe.error).with_context(|| format!("原子发布文件失败：{}", target_path.display()))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_tmp_no_overwrite(
    tmp: NamedTempFile,
    attempt_dir: &Path,
    canonical_root: &Path,
    normalized_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    target_name: &str,
) -> Result<PublishOutcome> {
    let target_path = attempt_dir.join(target_name);
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, &target_path)?;
    verify_attempt_dir(
        canonical_root,
        normalized_root,
        task_id,
        attempt,
        expected_dir_id,
    )?;

    match tmp.persist_noclobber(&target_path) {
        Ok(_) => Ok(PublishOutcome::Published),
        Err(pe) if pe.error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure_plain_file_with_self_alias_cleanup(attempt_dir, &target_path)?;
            drop(pe);
            Ok(PublishOutcome::AlreadyExists)
        }
        Err(pe) => {
            Err(pe.error).with_context(|| format!("原子发布文件失败：{}", target_path.display()))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_versioned_copy(
    attempt_dir: &Path,
    canonical_root: &Path,
    normalized_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    kind: &str,
    content: &str,
) -> Result<PathBuf> {
    let content_hash = sha256_hex_str(content);
    let hash8 = &content_hash[..8];
    'outer: for seq in 1..=100 {
        let file_name = if seq == 1 {
            format!("prompt.{kind}-{hash8}.md")
        } else {
            format!("prompt.{kind}-{hash8}-{seq}.md")
        };
        let candidate = attempt_dir.join(&file_name);
        loop {
            match fs::symlink_metadata(&candidate) {
                Ok(meta) => {
                    if is_link_or_junction(&meta) || !meta.is_file() {
                        bail!(
                            "目标版本文件为符号链接或非普通文件：{}",
                            candidate.display()
                        );
                    }
                    verify_attempt_dir(
                        canonical_root,
                        normalized_root,
                        task_id,
                        attempt,
                        expected_dir_id,
                    )?;
                    let existing = fs::read(&candidate)?;
                    if sha256_hex_bytes(&existing) == content_hash {
                        verify_attempt_dir(
                            canonical_root,
                            normalized_root,
                            task_id,
                            attempt,
                            expected_dir_id,
                        )?;
                        return Ok(candidate);
                    }
                    continue 'outer;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match publish_no_overwrite(
                        attempt_dir,
                        canonical_root,
                        normalized_root,
                        task_id,
                        attempt,
                        expected_dir_id,
                        &file_name,
                        content,
                    )? {
                        PublishOutcome::Published => return Ok(candidate),
                        PublishOutcome::AlreadyExists => continue,
                    }
                }
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("检查版本文件失败：{}", candidate.display()));
                }
            }
        }
    }
    bail!("无法分配不冲突的版本副本文件名（kind={kind}）");
}

fn simple_line_diff(old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    let mut out = String::from("--- prompt.md (on disk)\n+++ candidate (new)\n");
    for line in &old_lines[prefix..old_end] {
        out.push_str(&format!("-{line}\n"));
    }
    for line in &new_lines[prefix..new_end] {
        out.push_str(&format!("+{line}\n"));
    }
    out
}

fn meta_json_string(
    content_hash: &str,
    ctx: &WorkerContext,
    task_id: &str,
    attempt: u32,
) -> Result<String> {
    let meta = json!({
        "content_hash": content_hash,
        "cache_key": ctx.cache_key,
        "audience": "worker",
        "workflow_id": ctx.workflow_id,
        "stage_id": ctx.stage_id,
        "task_id": task_id,
        "attempt": attempt,
        "model": ctx.model,
        "depth": ctx.depth.as_str(),
    });
    Ok(serde_json::to_string_pretty(&meta)?)
}

#[allow(clippy::too_many_arguments)]
fn write_meta_safe(
    attempt_dir: &Path,
    canonical_root: &Path,
    raw_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    prompt_path: &Path,
    meta_path: &Path,
    content_hash: &str,
    ctx: &WorkerContext,
) -> Result<()> {
    let text = meta_json_string(content_hash, ctx, task_id, attempt)?;
    write_meta_text_safe(
        attempt_dir,
        canonical_root,
        raw_root,
        task_id,
        attempt,
        expected_dir_id,
        prompt_path,
        meta_path,
        &text,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_meta_text_safe(
    attempt_dir: &Path,
    canonical_root: &Path,
    raw_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    prompt_path: &Path,
    meta_path: &Path,
    text: &str,
) -> Result<()> {
    verify_attempt_dir(canonical_root, raw_root, task_id, attempt, expected_dir_id)?;
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, prompt_path)?;
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, meta_path)?;
    let tmp = stage_temp_file(attempt_dir, text)?;
    verify_attempt_dir(canonical_root, raw_root, task_id, attempt, expected_dir_id)?;
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, prompt_path)?;
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, meta_path)?;
    if let Err(pe) = tmp.persist(meta_path) {
        return Err(pe.error)
            .with_context(|| format!("更新元数据文件失败：{}", meta_path.display()));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingPublishRecord {
    tx_id: String,
    content_hash: String,
    cache_key: String,
    mode: String,
    workflow_id: String,
    stage_id: String,
    task_id: String,
    attempt: u32,
    model: Option<String>,
    depth: InstructionDepth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staged_file_id: Option<(u64, u64)>,
}

fn metadata_file_id(meta: &fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn meta_json_string_from_pending(rec: &PendingPublishRecord) -> Result<String> {
    let meta = json!({
        "content_hash": rec.content_hash,
        "cache_key": rec.cache_key,
        "audience": "worker",
        "workflow_id": rec.workflow_id,
        "stage_id": rec.stage_id,
        "task_id": rec.task_id,
        "attempt": rec.attempt,
        "model": rec.model,
        "depth": rec.depth.as_str(),
    });
    Ok(serde_json::to_string_pretty(&meta)?)
}

#[allow(clippy::too_many_arguments)]
fn write_meta_from_pending(
    attempt_dir: &Path,
    canonical_root: &Path,
    raw_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    prompt_path: &Path,
    meta_path: &Path,
    rec: &PendingPublishRecord,
) -> Result<()> {
    let text = meta_json_string_from_pending(rec)?;
    write_meta_text_safe(
        attempt_dir,
        canonical_root,
        raw_root,
        task_id,
        attempt,
        expected_dir_id,
        prompt_path,
        meta_path,
        &text,
    )
}

fn pending_matches_scope(
    rec: &PendingPublishRecord,
    workflow_id: &str,
    stage_id: &str,
    task_id: &str,
    attempt: u32,
) -> bool {
    rec.workflow_id == workflow_id
        && rec.stage_id == stage_id
        && rec.task_id == task_id
        && rec.attempt == attempt
}

fn parse_existing_pending_file(pending_path: &Path) -> Result<Option<PendingPublishRecord>> {
    match fs::symlink_metadata(pending_path) {
        Ok(_) => {
            ensure_plain_file(pending_path)?;
            let raw = fs::read_to_string(pending_path)
                .with_context(|| format!("读取待提交记录失败：{}", pending_path.display()))?;
            let rec = serde_json::from_str::<PendingPublishRecord>(&raw).with_context(|| {
                format!(
                    "发现无法识别的 .prompt.pending.json，拒绝覆盖或删除：{}",
                    pending_path.display()
                )
            })?;
            Ok(Some(rec))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("检查待提交记录失败：{}", pending_path.display())),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_pending_safe(
    attempt_dir: &Path,
    canonical_root: &Path,
    normalized_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    pending_path: &Path,
    content_hash: &str,
    mode: &str,
    ctx: &WorkerContext,
    staged_file_id: Option<(u64, u64)>,
) -> Result<PendingPublishRecord> {
    static TX_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, pending_path)?;
    let existing = parse_existing_pending_file(pending_path)?;
    if let Some(ref old) = existing
        && !pending_matches_scope(old, &ctx.workflow_id, &ctx.stage_id, task_id, attempt)
    {
        bail!(
            "发现归属其他任务/尝试的 .prompt.pending.json（{}/{}/{}/{}），拒绝覆盖：{}",
            old.workflow_id,
            old.stage_id,
            old.task_id,
            old.attempt,
            pending_path.display()
        );
    }
    let tx_id = format!(
        "{}-{}",
        std::process::id(),
        TX_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let rec = PendingPublishRecord {
        tx_id,
        content_hash: content_hash.to_string(),
        cache_key: ctx.cache_key.clone(),
        mode: mode.to_string(),
        workflow_id: ctx.workflow_id.clone(),
        stage_id: ctx.stage_id.clone(),
        task_id: task_id.to_string(),
        attempt,
        model: ctx.model.clone(),
        depth: ctx.depth,
        staged_file_id,
    };
    let text = serde_json::to_string_pretty(&rec)?;
    let tmp = stage_temp_file(attempt_dir, &text)?;
    verify_attempt_dir(
        canonical_root,
        normalized_root,
        task_id,
        attempt,
        expected_dir_id,
    )?;
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, pending_path)?;
    let recheck = parse_existing_pending_file(pending_path)?;
    match (existing.as_ref(), recheck.as_ref()) {
        (None, None) => {
            if let Err(pe) = tmp.persist_noclobber(pending_path) {
                return Err(pe.error)
                    .with_context(|| format!("写入待提交记录失败：{}", pending_path.display()));
            }
        }
        (Some(old), Some(cur))
            if cur.tx_id == old.tx_id
                && pending_matches_scope(
                    cur,
                    &ctx.workflow_id,
                    &ctx.stage_id,
                    task_id,
                    attempt,
                ) =>
        {
            if let Err(pe) = tmp.persist(pending_path) {
                return Err(pe.error)
                    .with_context(|| format!("写入待提交记录失败：{}", pending_path.display()));
            }
        }
        _ => bail!(
            "待提交记录在写入期间发生变化，拒绝覆盖：{}",
            pending_path.display()
        ),
    }
    Ok(rec)
}

#[allow(clippy::too_many_arguments)]
fn remove_pending_safe(
    attempt_dir: &Path,
    canonical_root: &Path,
    normalized_root: &Path,
    task_id: &str,
    attempt: u32,
    expected_dir_id: DirIdentity,
    pending_path: &Path,
    expected_tx: &PendingPublishRecord,
) -> Result<()> {
    verify_attempt_dir(
        canonical_root,
        normalized_root,
        task_id,
        attempt,
        expected_dir_id,
    )?;
    ensure_plain_file_with_self_alias_cleanup(attempt_dir, pending_path)?;
    let Some(disk) = parse_existing_pending_file(pending_path)? else {
        return Ok(());
    };
    if disk.tx_id == expected_tx.tx_id && disk.content_hash == expected_tx.content_hash {
        match fs::remove_file(pending_path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => {
                Err(e).with_context(|| format!("清理待提交记录失败：{}", pending_path.display()))
            }
        }
    } else {
        Ok(())
    }
}

fn read_meta_content_hash(meta_path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(meta_path) {
        Ok(_) => {
            ensure_plain_file(meta_path)?;
            let raw = fs::read_to_string(meta_path)?;
            Ok(serde_json::from_str::<Value>(&raw).ok().and_then(|v| {
                v.get("content_hash")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("检查元数据失败：{}", meta_path.display())),
    }
}

pub fn export_worker_prompt(
    artifact_root: &Path,
    task_id: &str,
    attempt: u32,
    ctx: &WorkerContext,
) -> Result<PromptExportResult> {
    validate_safe_slug(task_id)?;
    if attempt < 1 {
        bail!("attempt 必须 >= 1");
    }
    let normalized_root = normalize_root_for_symlink_check(artifact_root);
    let root_meta = fs::symlink_metadata(&normalized_root)
        .with_context(|| format!("artifact_root 不存在：{}", normalized_root.display()))?;
    if is_link_or_junction(&root_meta) || !root_meta.is_dir() {
        bail!(
            "artifact_root 必须是普通目录且非符号链接：{}",
            normalized_root.display()
        );
    }
    let canonical_root = normalized_root.canonicalize()?;
    let mut dir = normalized_root.clone();
    ensure_safe_dir_segment(&canonical_root, &mut dir, "workers")?;
    ensure_safe_dir_segment(&canonical_root, &mut dir, task_id)?;
    ensure_safe_dir_segment(&canonical_root, &mut dir, &attempt.to_string())?;
    let attempt_dir = dir;
    let canonical_attempt_dir = attempt_dir.canonicalize()?;
    if !canonical_attempt_dir.starts_with(&canonical_root)
        || canonical_attempt_dir == canonical_root
    {
        bail!("目录逃逸出 artifact_root：{}", attempt_dir.display());
    }
    let dir_id = dir_identity(&fs::symlink_metadata(&canonical_attempt_dir)?);

    verify_attempt_dir(&canonical_root, &normalized_root, task_id, attempt, dir_id)?;
    let lock_path = canonical_attempt_dir.join(".prompt.lock");
    ensure_plain_file(&lock_path)?;
    let _lock = acquire_exclusive_file_lock(&lock_path)?;
    verify_attempt_dir(&canonical_root, &normalized_root, task_id, attempt, dir_id)?;

    let prompt_path = attempt_dir.join("prompt.md");
    let meta_path = attempt_dir.join("prompt.meta.json");
    let pending_path = attempt_dir.join(".prompt.pending.json");
    ensure_plain_file_with_self_alias_cleanup(&attempt_dir, &prompt_path)?;
    ensure_plain_file_with_self_alias_cleanup(&attempt_dir, &meta_path)?;
    ensure_plain_file_with_self_alias_cleanup(&attempt_dir, &pending_path)?;

    let content = &ctx.rendered_markdown;
    let content_hash = sha256_hex_str(content);
    let build_result = |status, previous_hash, alternate_path, diff| PromptExportResult {
        status,
        path: prompt_path.clone(),
        meta_path: meta_path.clone(),
        content_hash: content_hash.clone(),
        previous_hash,
        cache_key: ctx.cache_key.clone(),
        alternate_path,
        diff,
    };

    let prompt_exists = match fs::symlink_metadata(&prompt_path) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            return Err(e).with_context(|| format!("检查文件失败：{}", prompt_path.display()));
        }
    };

    // Recover committed-but-unrecorded transaction before inspecting current hashes.
    if let Some(pending) = parse_existing_pending_file(&pending_path)? {
        if !pending_matches_scope(&pending, &ctx.workflow_id, &ctx.stage_id, task_id, attempt) {
            bail!(
                "发现归属其他任务/尝试的 .prompt.pending.json（{}/{}/{}/{}），拒绝认领或覆盖：{}",
                pending.workflow_id,
                pending.stage_id,
                pending.task_id,
                pending.attempt,
                pending_path.display()
            );
        }
        if prompt_exists {
            ensure_plain_file_with_self_alias_cleanup(&attempt_dir, &prompt_path)?;
            let prompt_meta = fs::metadata(&prompt_path)?;
            let prompt_id = metadata_file_id(&prompt_meta);
            let prompt_hash = sha256_hex_bytes(&fs::read(&prompt_path)?);
            let committed_match = prompt_hash == pending.content_hash && {
                #[cfg(unix)]
                {
                    pending.staged_file_id.is_some() && pending.staged_file_id == prompt_id
                }
                // Without stable file identity on non-Unix, never claim a same-content file
                // from a pending intent record alone.
                #[cfg(not(unix))]
                {
                    let _ = prompt_id;
                    false
                }
            };
            if committed_match {
                verify_attempt_dir(&canonical_root, &normalized_root, task_id, attempt, dir_id)?;
                write_meta_from_pending(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &prompt_path,
                    &meta_path,
                    &pending,
                )?;
                remove_pending_safe(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &pending_path,
                    &pending,
                )?;
            }
        }
    }

    if !prompt_exists {
        let tmp_prompt = stage_temp_file(&attempt_dir, content)?;
        let staged_file_id = metadata_file_id(&tmp_prompt.as_file().metadata()?);
        let pending = write_pending_safe(
            &attempt_dir,
            &canonical_root,
            &normalized_root,
            task_id,
            attempt,
            dir_id,
            &pending_path,
            &content_hash,
            "written",
            ctx,
            staged_file_id,
        )?;
        match publish_tmp_no_overwrite(
            tmp_prompt,
            &attempt_dir,
            &canonical_root,
            &normalized_root,
            task_id,
            attempt,
            dir_id,
            "prompt.md",
        ) {
            Ok(PublishOutcome::Published) => {
                write_meta_safe(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &prompt_path,
                    &meta_path,
                    &content_hash,
                    ctx,
                )?;
                remove_pending_safe(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &pending_path,
                    &pending,
                )?;
                return Ok(build_result(ExportStatus::Written, None, None, None));
            }
            Ok(PublishOutcome::AlreadyExists) => {
                remove_pending_safe(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &pending_path,
                    &pending,
                )?;
            }
            Err(e) => {
                let _ = remove_pending_safe(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &pending_path,
                    &pending,
                );
                return Err(e);
            }
        }
    }

    ensure_plain_file_with_self_alias_cleanup(&attempt_dir, &prompt_path)?;
    let existing_bytes = fs::read(&prompt_path)?;
    let existing_hash = sha256_hex_bytes(&existing_bytes);
    if existing_hash == content_hash {
        if read_meta_content_hash(&meta_path)?.as_deref() == Some(existing_hash.as_str()) {
            if let Some(pending) = parse_existing_pending_file(&pending_path)? {
                let prompt_id = metadata_file_id(&fs::metadata(&prompt_path)?);
                let belongs_to_current_file = pending_matches_scope(
                    &pending,
                    &ctx.workflow_id,
                    &ctx.stage_id,
                    task_id,
                    attempt,
                ) && pending.content_hash == existing_hash
                    && {
                        #[cfg(unix)]
                        {
                            pending.staged_file_id.is_some() && pending.staged_file_id == prompt_id
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = prompt_id;
                            false
                        }
                    };
                if belongs_to_current_file {
                    remove_pending_safe(
                        &attempt_dir,
                        &canonical_root,
                        &normalized_root,
                        task_id,
                        attempt,
                        dir_id,
                        &pending_path,
                        &pending,
                    )?;
                }
            }
            return Ok(build_result(ExportStatus::Unchanged, None, None, None));
        }
        return Ok(build_result(
            ExportStatus::ManualEditPreserved,
            Some(existing_hash),
            None,
            Some(String::new()),
        ));
    }
    let existing_text = String::from_utf8_lossy(&existing_bytes);

    let meta_matches =
        read_meta_content_hash(&meta_path)?.as_deref() == Some(existing_hash.as_str());

    if meta_matches {
        let prev_path = publish_versioned_copy(
            &attempt_dir,
            &canonical_root,
            &normalized_root,
            task_id,
            attempt,
            dir_id,
            "prev",
            &existing_text,
        )?;
        let tmp_prompt = stage_temp_file(&attempt_dir, content)?;
        verify_attempt_dir(&canonical_root, &normalized_root, task_id, attempt, dir_id)?;
        ensure_plain_file_with_self_alias_cleanup(&attempt_dir, &prompt_path)?;
        let recheck_hash = sha256_hex_bytes(&fs::read(&prompt_path)?);
        if recheck_hash == existing_hash {
            let staged_file_id = metadata_file_id(&tmp_prompt.as_file().metadata()?);
            let pending = write_pending_safe(
                &attempt_dir,
                &canonical_root,
                &normalized_root,
                task_id,
                attempt,
                dir_id,
                &pending_path,
                &content_hash,
                "updated",
                ctx,
                staged_file_id,
            )?;
            verify_attempt_dir(&canonical_root, &normalized_root, task_id, attempt, dir_id)?;
            ensure_plain_file_with_self_alias_cleanup(&attempt_dir, &prompt_path)?;
            let final_hash = sha256_hex_bytes(&fs::read(&prompt_path)?);
            if final_hash == existing_hash {
                if let Err(pe) = tmp_prompt.persist(&prompt_path) {
                    let _ = remove_pending_safe(
                        &attempt_dir,
                        &canonical_root,
                        &normalized_root,
                        task_id,
                        attempt,
                        dir_id,
                        &pending_path,
                        &pending,
                    );
                    return Err(pe.error)
                        .with_context(|| format!("更新提示词文件失败：{}", prompt_path.display()));
                }
                write_meta_safe(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &prompt_path,
                    &meta_path,
                    &content_hash,
                    ctx,
                )?;
                remove_pending_safe(
                    &attempt_dir,
                    &canonical_root,
                    &normalized_root,
                    task_id,
                    attempt,
                    dir_id,
                    &pending_path,
                    &pending,
                )?;
                return Ok(build_result(
                    ExportStatus::Updated,
                    Some(existing_hash),
                    Some(prev_path),
                    None,
                ));
            }
            drop(tmp_prompt);
            let _ = remove_pending_safe(
                &attempt_dir,
                &canonical_root,
                &normalized_root,
                task_id,
                attempt,
                dir_id,
                &pending_path,
                &pending,
            );
        } else {
            drop(tmp_prompt);
        }
    }

    // Never touch prompt.md or prompt.meta.json when preserving manual edits.
    ensure_plain_file(&prompt_path)?;
    let latest_bytes = fs::read(&prompt_path)?;
    let latest_hash = sha256_hex_bytes(&latest_bytes);
    let latest_text = String::from_utf8_lossy(&latest_bytes);
    let next_path = publish_versioned_copy(
        &attempt_dir,
        &canonical_root,
        &normalized_root,
        task_id,
        attempt,
        dir_id,
        "next",
        content,
    )?;
    let diff = simple_line_diff(&latest_text, content);
    Ok(build_result(
        ExportStatus::ManualEditPreserved,
        Some(latest_hash),
        Some(next_path),
        Some(diff),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::workflow::{WorkflowStage, WorkflowTransition};
    use tempfile::TempDir;

    fn base_def() -> WorkflowDefinition {
        WorkflowDefinition {
            id: "split-flow".into(),
            name: "Split".into(),
            description: "test".into(),
            tags: vec![],
            stages: vec![WorkflowStage {
                id: "code".into(),
                title: "Code".into(),
                kind: WorkflowStageKind::Task,
                role: Some("code".into()),
                pinned_agent: None,
                pinned_model: None,
                instruction: "LEGACY_MIXED {{task}} secret-route".into(),
                inputs: vec!["spec.md".into()],
                outputs: vec!["out.md".into()],
                check_command: None,
                on_fail_goto: None,
                transitions: vec![WorkflowTransition {
                    match_file: "out.md".into(),
                    match_pattern: "OK".into(),
                    goto: "verify".into(),
                }],
                next_stage: Some("verify".into()),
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
        }
    }

    fn split_def() -> WorkflowDefinition {
        let mut def = base_def();
        def.host_protocol = Some("HOST_PROTOCOL_SIDEcar {{slug}}".into());
        def.stages[0].host_instruction = Some("Host only: run {{task}}".into());
        def.stages[0].worker_instruction =
            Some("Worker only: implement {{task}} on {{slug}}".into());
        def.stages[0].summary = Some("Summary line".into());
        def
    }

    fn wreq<'a>(brief: &'a str, ac: &'a [String]) -> WorkerContextRequest<'a> {
        static EMPTY_SNIPPETS: std::sync::LazyLock<BTreeMap<String, String>> =
            std::sync::LazyLock::new(BTreeMap::new);
        WorkerContextRequest {
            task: Some("fix-bug"),
            slug: Some("feat-x"),
            visit: 1,
            task_id: Some("T01"),
            attempt: Some(1),
            model: Some("model-a"),
            depth: InstructionDepth::Detailed,
            task_brief: Some(brief),
            contract_refs: &[],
            input_snippets: &EMPTY_SNIPPETS,
            allowed_write: &[],
            allowed_create: &[],
            forbidden_write: &[],
            acceptance_criteria: ac,
            retry_reason: None,
            previous_brief_ref: None,
            max_input_tokens: None,
            reserve_tokens: None,
            planning_unknown: false,
        }
    }

    #[test]
    fn serde_hash_and_split_flag() {
        let legacy = base_def();
        assert!(!legacy.is_split_prompt_definition());
        let legacy_toml = toml::to_string(&legacy).unwrap();
        assert!(!legacy_toml.contains("host_protocol"));
        let split = split_def();
        assert!(split.is_split_prompt_definition());
        assert_ne!(legacy.definition_hash(), split.definition_hash());
        let mut changed = split.clone();
        changed.stages[0].worker_instruction = Some("other".into());
        assert_ne!(split.definition_hash(), changed.definition_hash());
    }

    #[test]
    fn host_worker_isolation_and_legacy_mixed_never_forwarded() {
        let split = split_def();
        let h = build_host_context(
            &split,
            "code",
            &HostContextRequest {
                task: Some("T"),
                slug: Some("S"),
                visit: 1,
            },
        )
        .unwrap();
        assert!(!h.data.legacy_definition);
        assert!(h.data.host_protocol.is_some());
        assert!(h.data.transitions.len() == 1);
        assert!(h.data.host_instruction.contains("Host only: run T"));

        let ac1 = ["AC1".to_string()];
        let mut req = wreq("brief", &ac1);
        req.task = Some("T");
        let w = build_worker_context(&split, "code", &req).unwrap();
        assert_eq!(w.data.audience, ContextAudience::Worker);
        assert!(!w.data.rendered_markdown.contains("HOST_PROTOCOL_SIDEcar"));
        assert!(!w.data.rendered_markdown.contains("Host only:"));
        assert!(!w.data.rendered_markdown.contains("secret-route"));
        assert!(!w.data.rendered_markdown.contains("verify"));
        let json = serde_json::to_string(&w.data).unwrap();
        assert!(!json.contains("host_protocol"));
        assert!(!json.contains("transitions"));
        assert!(!json.contains("next_stage"));

        let legacy = base_def();
        let lw = build_worker_context(&legacy, "code", &req).unwrap();
        assert!(lw.data.legacy_definition);
        assert!(lw.data.worker_template.is_empty());
        assert_eq!(lw.completeness, Completeness::Partial);
        assert!(
            lw.diagnostics
                .iter()
                .any(|d| d.code == "legacy_mixed_instruction")
        );
        assert!(!lw.data.rendered_markdown.contains("LEGACY_MIXED"));

        let mut missing_new = split.clone();
        missing_new.stages[0].worker_instruction = None;
        let mw = build_worker_context(&missing_new, "code", &req).unwrap();
        assert!(mw.data.worker_template.is_empty());
        assert!(
            mw.diagnostics
                .iter()
                .any(|d| d.code == "missing_worker_instruction")
        );
    }

    #[test]
    fn single_pass_interpolation_and_data_block_isolation() {
        let mut def = split_def();
        def.stages[0].worker_instruction =
            Some("Goal {{task}} / slug={{slug}} / f={{feature_slug}}".into());
        let ac = vec!["AC".to_string()];
        let mut req = wreq("b", &ac);
        req.task = Some("literal {{slug}} and {{task}}");
        let w = build_worker_context(&def, "code", &req).unwrap();
        assert_eq!(w.completeness, Completeness::Complete);
        assert_eq!(
            w.data.worker_template,
            "Goal literal {{slug}} and {{task}} / slug=feat-x / f=feat-x"
        );

        // Data blocks carry placeholders that must never expand.
        let ac2 = ["AC {{slug}}".to_string()];
        let mut req2 = wreq("Fix {{task}} in {{slug}}", &ac2);
        let snippets = BTreeMap::from([("a.rs".to_string(), "let x = \"{{task}}\";".to_string())]);
        req2.input_snippets = &snippets;
        req2.retry_reason = Some("failed {{task}}");
        let w2 = build_worker_context(&split_def(), "code", &req2).unwrap();
        assert!(
            w2.data
                .rendered_markdown
                .contains("Fix {{task}} in {{slug}}")
        );
        assert!(w2.data.rendered_markdown.contains("let x = \"{{task}}\";"));
        assert!(w2.data.rendered_markdown.contains("failed {{task}}"));
    }

    #[test]
    fn missing_unknown_and_unclosed_variables() {
        let mut def = split_def();
        def.stages[0].worker_instruction =
            Some("{{task}} {{slug}} {{unknown_x}} {{unclosed".into());
        let ac = vec!["AC".to_string()];
        let mut req = wreq("b", &ac);
        req.task = None;
        req.slug = None;
        let w = build_worker_context(&def, "code", &req).unwrap();
        assert_eq!(w.completeness, Completeness::Partial);
        assert!(
            w.data
                .worker_template
                .contains("{{task}} {{slug}} {{unknown_x}} {{unclosed")
        );
        assert!(w.data.missing_variables.contains(&"task".to_string()));
        assert!(w.data.missing_variables.contains(&"slug".to_string()));
        assert!(w.data.missing_variables.contains(&"unknown_x".to_string()));
        assert!(
            w.diagnostics
                .iter()
                .filter(|d| d.code == "missing_variable")
                .count()
                >= 4
        );
    }

    #[test]
    fn depth_gaps_and_planning_warning() {
        let def = split_def();
        let mut req = wreq("", &[]);
        req.task_brief = None;
        req.depth = InstructionDepth::Brief;
        let b = build_worker_context(&def, "code", &req).unwrap();
        assert_eq!(b.data.depth_gaps.len(), 1);
        assert!(b.data.depth_gaps[0].contains("acceptance_criteria"));

        req.depth = InstructionDepth::Guided;
        let g = build_worker_context(&def, "code", &req).unwrap();
        assert!(
            g.data
                .depth_gaps
                .iter()
                .any(|s| s.contains("contract_refs"))
        );

        req.depth = InstructionDepth::Detailed;
        req.planning_unknown = true;
        let d = build_worker_context(&def, "code", &req).unwrap();
        assert!(
            d.data
                .depth_gaps
                .iter()
                .any(|s| s.contains("forbidden_write"))
        );
        assert!(d.data.depth_gaps.iter().any(|s| s.contains("验证或回报")));
        assert!(d.data.planning_capability_warning.is_some());
        assert!(
            d.diagnostics
                .iter()
                .any(|x| x.code == "planning_capability_unknown")
        );
    }

    #[test]
    fn budget_trim_and_split_suggestion() {
        let def = split_def();
        let ac = vec!["AC verify cargo test".to_string()];
        let long_brief = "背".repeat(400);
        let mut req = wreq(&long_brief, &ac);
        req.max_input_tokens = Some(50);
        req.reserve_tokens = Some(10);
        let w = build_worker_context(&def, "code", &req).unwrap();
        let b = w.data.budget_advice.unwrap();
        assert!(b.over_budget);
        assert_eq!(b.available_input_tokens, 40);
        assert_eq!(b.estimator, "heuristic_chars_div_4");
        assert!(!b.trim_order.is_empty());
        assert!(b.suggest_split_task);
        assert!(
            w.diagnostics
                .iter()
                .any(|d| d.code == "context_over_budget")
        );
    }

    #[test]
    fn cache_key_sensitivity() {
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let base = build_worker_context(&def, "code", &wreq("b", &ac))
            .unwrap()
            .data
            .cache_key;
        let mut r1 = wreq("b", &ac);
        r1.attempt = Some(2);
        assert_ne!(
            base,
            build_worker_context(&def, "code", &r1)
                .unwrap()
                .data
                .cache_key
        );
        let mut r2 = wreq("b", &ac);
        r2.model = Some("model-b");
        assert_ne!(
            base,
            build_worker_context(&def, "code", &r2)
                .unwrap()
                .data
                .cache_key
        );
        let mut r3 = wreq("b", &ac);
        r3.retry_reason = Some("retry because X");
        assert_ne!(
            base,
            build_worker_context(&def, "code", &r3)
                .unwrap()
                .data
                .cache_key
        );
        let r4 = wreq("changed brief", &ac);
        assert_ne!(
            base,
            build_worker_context(&def, "code", &r4)
                .unwrap()
                .data
                .cache_key
        );
    }

    #[test]
    fn export_lifecycle_and_attempt_isolation() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let mut ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let r1 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r1.status, ExportStatus::Written);
        assert!(r1.meta_path.exists());
        let r2 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r2.status, ExportStatus::Unchanged);

        // Attempt 2 is isolated from attempt 1.
        let r_other = export_worker_prompt(tmp.path(), "T01", 2, &ctx).unwrap();
        assert_eq!(r_other.status, ExportStatus::Written);
        assert_ne!(r1.path, r_other.path);

        // Unmanaged external content change -> Updated via meta hash match after our own new write.
        ctx.rendered_markdown.push_str("\nmore content v2\n");
        let r3 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r3.status, ExportStatus::Updated);
        assert!(r3.previous_hash.is_some());
        let prev = r3.alternate_path.clone().unwrap();
        assert!(prev.exists());
        assert!(fs::read_to_string(&prev).unwrap().contains("Worker only"));

        // Manual edit on disk (meta hash now mismatches disk) -> ManualEditPreserved.
        fs::write(&r1.path, "manual human edit\n").unwrap();
        let before_meta = fs::read_to_string(&r1.meta_path).unwrap();
        ctx.rendered_markdown.push_str("candidate v3\n");
        let r4 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r4.status, ExportStatus::ManualEditPreserved);
        assert_eq!(fs::read_to_string(&r1.path).unwrap(), "manual human edit\n");
        assert_eq!(fs::read_to_string(&r1.meta_path).unwrap(), before_meta);
        assert!(r4.alternate_path.as_ref().unwrap().exists());
        assert!(r4.diff.as_ref().unwrap().contains("+"));
    }

    #[test]
    fn export_rejects_bad_ids_and_symlinks() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        assert!(export_worker_prompt(tmp.path(), "../evil", 1, &ctx).is_err());
        assert!(export_worker_prompt(tmp.path(), "T01", 0, &ctx).is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = tmp.path().join("outside");
            fs::create_dir_all(&outside).unwrap();
            symlink(&outside, tmp.path().join("workers")).unwrap();
            assert!(export_worker_prompt(tmp.path(), "T01", 1, &ctx).is_err());

            fs::remove_file(tmp.path().join("workers")).unwrap();
            fs::create_dir_all(tmp.path().join("workers/T01/1")).unwrap();
            let target = tmp.path().join("target.md");
            fs::write(&target, "secret").unwrap();
            symlink(&target, tmp.path().join("workers/T01/1/prompt.md")).unwrap();
            assert!(export_worker_prompt(tmp.path(), "T01", 1, &ctx).is_err());
            assert_eq!(fs::read_to_string(&target).unwrap(), "secret");
        }
    }

    #[test]
    fn instruction_depth_roundtrip() {
        assert_eq!(InstructionDepth::default(), InstructionDepth::Detailed);
        assert_eq!(
            InstructionDepth::from_str_opt("Brief"),
            Some(InstructionDepth::Brief)
        );
        assert_eq!(
            InstructionDepth::from_str_opt("guided").unwrap().as_str(),
            "guided"
        );
        assert_eq!(InstructionDepth::from_str_opt("nope"), None);
    }

    #[test]
    fn budget_advice_counts_constraints_and_contracts_as_core() {
        let def = split_def();
        let ac = vec!["AC1".to_string()];
        let big_forbidden = vec!["x".repeat(4000)];
        let big_contracts = vec!["c".repeat(4000)];
        let mut req = wreq("goal", &ac);
        req.forbidden_write = &big_forbidden;
        req.max_input_tokens = Some(100);
        let w = build_worker_context(&def, "code", &req).unwrap();
        let b = w.data.budget_advice.unwrap();
        assert!(b.over_budget);
        assert!(
            b.suggest_split_task,
            "large forbidden_write must trigger split: {b:?}"
        );

        let mut req2 = wreq("goal", &ac);
        req2.contract_refs = &big_contracts;
        req2.max_input_tokens = Some(100);
        let w2 = build_worker_context(&def, "code", &req2).unwrap();
        let b2 = w2.data.budget_advice.unwrap();
        assert!(b2.over_budget);
        assert!(
            b2.suggest_split_task,
            "large contract_refs must trigger split: {b2:?}"
        );

        let mut snippets = BTreeMap::new();
        snippets.insert("big.rs".to_string(), "y".repeat(20000));
        let small_forbidden = vec!["src/main.rs".to_string()];
        let small_contracts = vec!["contract.md".to_string()];
        let mut req3 = wreq("goal", &ac);
        req3.forbidden_write = &small_forbidden;
        req3.contract_refs = &small_contracts;
        req3.input_snippets = &snippets;
        req3.max_input_tokens = Some(100);
        req3.reserve_tokens = Some(10);
        let w3 = build_worker_context(&def, "code", &req3).unwrap();
        let b3 = w3.data.budget_advice.unwrap();
        assert!(b3.over_budget);
        assert!(
            !b3.suggest_split_task,
            "large snippets with small core constraints must not split: {b3:?}"
        );
    }

    #[test]
    fn identity_zero_visit_and_attempt_rejected() {
        let def = split_def();
        assert!(
            build_host_context(
                &def,
                "code",
                &HostContextRequest {
                    task: None,
                    slug: None,
                    visit: 0
                }
            )
            .is_err()
        );
        let ac = ["AC".to_string()];
        let mut req = wreq("b", &ac);
        req.visit = 0;
        assert!(build_worker_context(&def, "code", &req).is_err());
        let mut req2 = wreq("b", &ac);
        req2.attempt = Some(0);
        assert!(build_worker_context(&def, "code", &req2).is_err());
    }

    #[test]
    fn export_existing_file_without_meta_never_overwritten() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let d = tmp.path().join("workers/T01/1");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("prompt.md"), "external content without meta\n").unwrap();
        let r = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r.status, ExportStatus::ManualEditPreserved);
        assert!(!r.meta_path.exists());
        assert_eq!(
            fs::read_to_string(d.join("prompt.md")).unwrap(),
            "external content without meta\n"
        );
        assert!(r.alternate_path.unwrap().exists());
    }

    #[test]
    fn export_preserves_existing_prev_and_next_and_rejects_symlinks() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let mut ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let r1 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r1.status, ExportStatus::Written);
        let old_content = fs::read_to_string(&r1.path).unwrap();
        let old_hash8 = &sha256_hex_str(&old_content)[..8];

        ctx.rendered_markdown.push_str("\nversion 2 body\n");
        let dir = r1.path.parent().unwrap();
        let prev_base = dir.join(format!("prompt.prev-{old_hash8}.md"));
        fs::write(&prev_base, "sentinel prev").unwrap();
        let r2 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r2.status, ExportStatus::Updated);
        assert_eq!(fs::read_to_string(&prev_base).unwrap(), "sentinel prev");
        let prev2 = r2.alternate_path.unwrap();
        assert_eq!(
            prev2.file_name().unwrap().to_str().unwrap(),
            format!("prompt.prev-{old_hash8}-2.md")
        );
        assert_eq!(fs::read_to_string(&prev2).unwrap(), old_content);

        // Manual edit: next-* collision with different content must produce -2.md.
        fs::write(&r1.path, "manual edit on disk\n").unwrap();
        let new_hash8 = &sha256_hex_str(&ctx.rendered_markdown)[..8];
        let next_base = dir.join(format!("prompt.next-{new_hash8}.md"));
        fs::write(&next_base, "sentinel next").unwrap();
        let meta_before = fs::read_to_string(&r1.meta_path).unwrap();
        let r3 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r3.status, ExportStatus::ManualEditPreserved);
        assert_eq!(fs::read_to_string(&next_base).unwrap(), "sentinel next");
        assert_eq!(
            fs::read_to_string(&r1.path).unwrap(),
            "manual edit on disk\n"
        );
        assert_eq!(fs::read_to_string(&r1.meta_path).unwrap(), meta_before);
        let next2 = r3.alternate_path.unwrap();
        assert_eq!(
            next2.file_name().unwrap().to_str().unwrap(),
            format!("prompt.next-{new_hash8}-2.md")
        );
        assert_eq!(fs::read_to_string(&next2).unwrap(), ctx.rendered_markdown);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // prev-* symlink -> Err, external target untouched, prompt.md untouched.
            let tmp_p = TempDir::new().unwrap();
            let mut c = build_worker_context(&def, "code", &wreq("v1", &ac))
                .unwrap()
                .data;
            let rp = export_worker_prompt(tmp_p.path(), "T01", 1, &c).unwrap();
            let disk_old = fs::read_to_string(&rp.path).unwrap();
            let old_h8 = &sha256_hex_str(&disk_old)[..8];
            c.rendered_markdown.push_str("\nupdated for symlink test\n");
            let outside = tmp_p.path().join("outside-target.txt");
            fs::write(&outside, "outside intact").unwrap();
            symlink(
                &outside,
                rp.path
                    .parent()
                    .unwrap()
                    .join(format!("prompt.prev-{old_h8}.md")),
            )
            .unwrap();
            assert!(export_worker_prompt(tmp_p.path(), "T01", 1, &c).is_err());
            assert_eq!(fs::read_to_string(&outside).unwrap(), "outside intact");
            assert_eq!(fs::read_to_string(&rp.path).unwrap(), disk_old);

            // next-* symlink -> Err, external target untouched, prompt.md untouched.
            fs::write(&rp.path, "manual change\n").unwrap();
            let new_h8 = &sha256_hex_str(&c.rendered_markdown)[..8];
            symlink(
                &outside,
                rp.path
                    .parent()
                    .unwrap()
                    .join(format!("prompt.next-{new_h8}.md")),
            )
            .unwrap();
            assert!(export_worker_prompt(tmp_p.path(), "T01", 1, &c).is_err());
            assert_eq!(fs::read_to_string(&outside).unwrap(), "outside intact");
            assert_eq!(fs::read_to_string(&rp.path).unwrap(), "manual change\n");
        }
    }

    #[test]
    fn host_context_request_default_has_valid_visit() {
        let def = split_def();
        let req = HostContextRequest::default();
        assert_eq!(req.visit, 1);
        assert!(build_host_context(&def, "code", &req).is_ok());
    }

    #[test]
    #[cfg(unix)]
    fn export_rejects_decorated_symlink_root() {
        use std::os::unix::fs::symlink;
        let tmp = TempDir::new().unwrap();
        let real_root = tmp.path().join("real");
        fs::create_dir_all(&real_root).unwrap();
        let root_link = tmp.path().join("root_link");
        symlink(&real_root, &root_link).unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let variants = [
            root_link.join(""),
            PathBuf::from(format!("{}/", root_link.display())),
            root_link.join("."),
            root_link.join("./."),
        ];
        for p in variants {
            assert!(
                export_worker_prompt(&p, "T01", 1, &ctx).is_err(),
                "should reject {p:?}"
            );
        }
    }

    #[test]
    fn export_does_not_claim_unmanaged_same_content_without_meta_or_pending() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let d = tmp.path().join("workers/T01/1");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("prompt.md"), &ctx.rendered_markdown).unwrap();
        let r = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r.status, ExportStatus::ManualEditPreserved);
        assert_eq!(
            r.previous_hash.as_deref(),
            Some(sha256_hex_str(&ctx.rendered_markdown).as_str())
        );
        assert!(r.alternate_path.is_none());
        assert_eq!(r.diff.as_deref(), Some(""));
        assert!(!r.meta_path.exists());
        assert_eq!(
            fs::read_to_string(d.join("prompt.md")).unwrap(),
            ctx.rendered_markdown
        );
    }

    #[cfg(unix)]
    #[test]
    fn export_recovers_meta_when_matching_pending_exists() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let orig_req = wreq("v1", &ac);
        let orig_ctx = build_worker_context(&def, "code", &orig_req).unwrap().data;
        let d = tmp.path().join("workers/T01/1");
        fs::create_dir_all(&d).unwrap();
        let content_hash = sha256_hex_str(&orig_ctx.rendered_markdown);
        fs::write(d.join("prompt.md"), &orig_ctx.rendered_markdown).unwrap();
        #[cfg(unix)]
        let staged_file_id = {
            use std::os::unix::fs::MetadataExt;
            let m = fs::metadata(d.join("prompt.md")).unwrap();
            Some((m.dev(), m.ino()))
        };
        #[cfg(not(unix))]
        let staged_file_id = None;
        let rec = PendingPublishRecord {
            tx_id: "test-tx-1".to_string(),
            content_hash: content_hash.clone(),
            cache_key: orig_ctx.cache_key.clone(),
            mode: "written".to_string(),
            workflow_id: orig_ctx.workflow_id.clone(),
            stage_id: orig_ctx.stage_id.clone(),
            task_id: "T01".to_string(),
            attempt: 1,
            model: orig_ctx.model.clone(),
            depth: orig_ctx.depth,
            staged_file_id,
        };
        let pending_path = d.join(".prompt.pending.json");
        fs::write(&pending_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

        // New request has identical body but different model, depth, and thus cache_key.
        let mut new_req = wreq("v1", &ac);
        new_req.model = Some("model-b");
        new_req.depth = InstructionDepth::Brief;
        let new_ctx = build_worker_context(&def, "code", &new_req).unwrap().data;
        assert_ne!(new_ctx.cache_key, orig_ctx.cache_key);
        assert_ne!(new_ctx.model, orig_ctx.model);

        let r = export_worker_prompt(tmp.path(), "T01", 1, &new_ctx).unwrap();
        assert_eq!(r.status, ExportStatus::Unchanged);
        assert!(r.meta_path.exists());
        assert!(!pending_path.exists());
        let meta: Value = serde_json::from_str(&fs::read_to_string(&r.meta_path).unwrap()).unwrap();
        assert_eq!(
            meta.get("content_hash").and_then(Value::as_str),
            Some(content_hash.as_str())
        );
        assert_eq!(
            meta.get("model").and_then(Value::as_str),
            orig_ctx.model.as_deref()
        );
        assert_eq!(
            meta.get("depth").and_then(Value::as_str),
            Some(orig_ctx.depth.as_str())
        );
        assert_eq!(
            meta.get("cache_key").and_then(Value::as_str),
            Some(orig_ctx.cache_key.as_str())
        );
    }

    #[test]
    #[cfg(unix)]
    fn export_does_not_claim_user_file_after_uncommitted_pending() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let d = tmp.path().join("workers/T01/1");
        fs::create_dir_all(&d).unwrap();
        let content_hash = sha256_hex_str(&ctx.rendered_markdown);
        // Keep tmp_staged alive while creating the user's file so inode reuse is impossible.
        let tmp_staged = stage_temp_file(&d, &ctx.rendered_markdown).unwrap();
        let staged_meta = fs::metadata(tmp_staged.path()).unwrap();
        let staged_file_id = Some((staged_meta.dev(), staged_meta.ino()));

        fs::write(d.join("prompt.md"), &ctx.rendered_markdown).unwrap();
        let user_meta = fs::metadata(d.join("prompt.md")).unwrap();
        assert_ne!(Some((user_meta.dev(), user_meta.ino())), staged_file_id);
        drop(tmp_staged);
        let rec = PendingPublishRecord {
            tx_id: "uncommitted-tx".to_string(),
            content_hash: content_hash.clone(),
            cache_key: ctx.cache_key.clone(),
            mode: "written".to_string(),
            workflow_id: ctx.workflow_id.clone(),
            stage_id: ctx.stage_id.clone(),
            task_id: "T01".to_string(),
            attempt: 1,
            model: ctx.model.clone(),
            depth: ctx.depth,
            staged_file_id,
        };
        let pending_path = d.join(".prompt.pending.json");
        fs::write(&pending_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

        let r = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r.status, ExportStatus::ManualEditPreserved);
        assert!(!r.meta_path.exists());
        assert!(
            pending_path.exists(),
            "unmatched pending must not be deleted"
        );
        assert_eq!(
            fs::read_to_string(d.join("prompt.md")).unwrap(),
            ctx.rendered_markdown
        );
    }

    #[test]
    #[cfg(unix)]
    fn export_recovers_committed_pending_before_different_content_update() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx_a = build_worker_context(&def, "code", &wreq("body A", &ac))
            .unwrap()
            .data;
        let d = tmp.path().join("workers/T01/1");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("prompt.md"), &ctx_a.rendered_markdown).unwrap();
        let m = fs::metadata(d.join("prompt.md")).unwrap();
        let rec = PendingPublishRecord {
            tx_id: "committed-a".to_string(),
            content_hash: sha256_hex_str(&ctx_a.rendered_markdown),
            cache_key: ctx_a.cache_key.clone(),
            mode: "written".to_string(),
            workflow_id: ctx_a.workflow_id.clone(),
            stage_id: ctx_a.stage_id.clone(),
            task_id: "T01".to_string(),
            attempt: 1,
            model: ctx_a.model.clone(),
            depth: ctx_a.depth,
            staged_file_id: Some((m.dev(), m.ino())),
        };
        let pending_path = d.join(".prompt.pending.json");
        fs::write(&pending_path, serde_json::to_string_pretty(&rec).unwrap()).unwrap();

        let ctx_b = build_worker_context(&def, "code", &wreq("body B different", &ac))
            .unwrap()
            .data;
        let r = export_worker_prompt(tmp.path(), "T01", 1, &ctx_b).unwrap();
        assert_eq!(r.status, ExportStatus::Updated);
        let prev_path = r.alternate_path.unwrap();
        assert_eq!(
            fs::read_to_string(&prev_path).unwrap(),
            ctx_a.rendered_markdown
        );
        assert_eq!(
            fs::read_to_string(&r.path).unwrap(),
            ctx_b.rendered_markdown
        );
        assert!(!pending_path.exists());
        let meta: Value = serde_json::from_str(&fs::read_to_string(&r.meta_path).unwrap()).unwrap();
        assert_eq!(
            meta.get("content_hash").and_then(Value::as_str),
            Some(sha256_hex_str(&ctx_b.rendered_markdown).as_str())
        );
    }

    #[test]
    fn export_refuses_to_delete_or_overwrite_unrecognized_pending_file() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let d = tmp.path().join("workers/T01/1");
        fs::create_dir_all(&d).unwrap();
        let pending_path = d.join(".prompt.pending.json");
        fs::write(&pending_path, "not json").unwrap();
        assert!(export_worker_prompt(tmp.path(), "T01", 1, &ctx).is_err());
        assert_eq!(fs::read_to_string(&pending_path).unwrap(), "not json");
        assert!(!d.join("prompt.md").exists());
    }

    #[test]
    #[cfg(unix)]
    fn export_cleans_own_stale_temp_hardlink_but_rejects_external_hardlink() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let r1 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        let attempt_dir = r1.path.parent().unwrap().to_path_buf();
        let stale_link = attempt_dir.join(".preen-ctx-stale");
        fs::hard_link(&r1.path, &stale_link).unwrap();
        assert_eq!(fs::symlink_metadata(&r1.path).unwrap().nlink(), 2);

        let r2 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap();
        assert_eq!(r2.status, ExportStatus::Unchanged);
        assert!(!stale_link.exists());
        assert_eq!(fs::symlink_metadata(&r1.path).unwrap().nlink(), 1);

        // External hardlink alias must be rejected and left untouched.
        let external_link = tmp.path().join("external-hardlink.md");
        fs::hard_link(&r1.path, &external_link).unwrap();
        assert!(export_worker_prompt(tmp.path(), "T01", 1, &ctx).is_err());
        assert!(external_link.exists());
        assert_eq!(fs::symlink_metadata(&r1.path).unwrap().nlink(), 2);
    }

    #[test]
    fn export_refuses_to_overwrite_foreign_pending_record() {
        let tmp = TempDir::new().unwrap();
        let def = split_def();
        let ac = vec!["AC".to_string()];
        let ctx = build_worker_context(&def, "code", &wreq("v1", &ac))
            .unwrap()
            .data;
        let d = tmp.path().join("workers/T01/1");
        fs::create_dir_all(&d).unwrap();
        let pending_path = d.join(".prompt.pending.json");
        let foreign = PendingPublishRecord {
            tx_id: "foreign-tx-1".to_string(),
            content_hash: sha256_hex_str(&ctx.rendered_markdown),
            cache_key: ctx.cache_key.clone(),
            mode: "written".to_string(),
            workflow_id: ctx.workflow_id.clone(),
            stage_id: ctx.stage_id.clone(),
            task_id: "OTHER".to_string(),
            attempt: 99,
            model: ctx.model.clone(),
            depth: ctx.depth,
            staged_file_id: None,
        };
        let foreign_raw = serde_json::to_string_pretty(&foreign).unwrap();
        fs::write(&pending_path, &foreign_raw).unwrap();

        // Case 1: no prompt.md yet — must refuse instead of overwriting foreign pending.
        let err = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap_err();
        assert!(err.to_string().contains("归属其他任务/尝试"));
        assert_eq!(fs::read_to_string(&pending_path).unwrap(), foreign_raw);
        assert!(!d.join("prompt.md").exists());

        // Case 2: prompt.md exists — must also refuse instead of claiming or overwriting.
        fs::write(d.join("prompt.md"), &ctx.rendered_markdown).unwrap();
        let err2 = export_worker_prompt(tmp.path(), "T01", 1, &ctx).unwrap_err();
        assert!(err2.to_string().contains("归属其他任务/尝试"));
        assert_eq!(fs::read_to_string(&pending_path).unwrap(), foreign_raw);
        assert!(!d.join("prompt.meta.json").exists());
    }

    #[test]
    fn host_context_markdown_includes_branches_and_next_stage() {
        let mut def = split_def();
        def.stages[0].next_stage = Some("done".to_string());
        let env = build_host_context(
            &def,
            "code",
            &HostContextRequest {
                task: Some("demo"),
                slug: Some("s1"),
                visit: 1,
            },
        )
        .unwrap();
        assert!(env.data.rendered_markdown.contains("## Branches"));
        assert!(env.data.rendered_markdown.contains("OK"));
        assert!(env.data.rendered_markdown.contains("verify"));
        assert!(env.data.rendered_markdown.contains("next_stage -> `done`"));
    }
}
