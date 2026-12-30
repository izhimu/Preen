//! CLI subcommands for AI Providers & Quota reporting (`preen provider`, `preen quota`),
//! Deterministic Role Routing (`preen route`), and Stage DAG Workflows (`preen flow`).

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, IsTerminal, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::Subcommand;
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    core::{
        agent_manager::{ManagedAgentId, scan_agent_presence_fast},
        apply::inspect_host_agents,
        flow_compile::{
            CompileLevel, CompileRequest, DEFAULT_L0_MIN_REDUCTION_PCT, DEFAULT_L0_TOKEN_BUDGET,
            MountDefinitionSource, TokenizerMeasurement,
            apply_and_persist_compiled_mounts_from_source, compile_workflow,
            preview_compiled_mounts,
        },
        flow_context::{
            ContextAudience, HostContextRequest, InstructionDepth, WorkerContextRequest,
            build_host_context, build_worker_context, export_worker_prompt,
        },
        flow_snapshot::{
            CaptureOptions, CapturePoint, ScanLimits, SnapshotEvent, SnapshotManifest,
            SnapshotRecordOutcome, VerificationEvidence, VerificationStatus, VerifyFreshness,
            VerifyOutcome, capture_snapshot, collect_evidences_from_events, diff_snapshots,
            evaluate_verifications, find_sensitive_key, load_all_run_snapshots,
            load_legacy_stamp_status, load_snapshot, load_snapshot_events, record_snapshot_event,
            save_snapshot, write_set_from_tasks_file,
        },
        flow_tasks::{
            AdvisoryEnvelope, BatchSuggestion, Completeness, ConcurrencyPolicy, Diagnostic,
            FLOW_TASKS_SCHEMA_VERSION, FlowMode, GraphAnalysis, JoinView, LegacyJoinFile,
            NormalizedPlan, NormalizedTask, PlanDiff, ReadyView, RecordOutcome, TaskEvent,
            TaskView, analyze_task_graph, compute_join_view, compute_ready_tasks,
            derive_task_views, diff_plans, load_legacy_join, load_legacy_receipts,
            load_normalized_plan, load_task_events, normalize_plan, parse_task_plan_json,
            record_task_event, save_normalized_plan, suggest_batches,
        },
        model::{AgentId, SkillEntry, SkillSource},
        provider_quota::{
            ModelConfig, ProbeJsonPayload, ProviderConfig, QuotaHealthLevel, QuotaLedger,
            QuotaWindowKind, RoleCandidateRule, RoutingRoleConfig, format_countdown,
            parse_compact_duration, resolve_role_route, run_provider_probe_command,
            validate_model_id,
        },
        registry::{OwnershipLedger, PreenConfig},
        workflow::{
            WorkflowDefinition, WorkflowRegistryEntry, advance_workflow_run, cache_run_definition,
            delete_managed_workflow, import_workflow_toml_file, inspect_flow_run,
            load_flow_run_state, load_run_definition, load_workflow_definition,
            new_blank_workflow_definition, pin_run_definition, save_workflow_definition,
            scan_workflows_store, set_workflow_agent_enabled, start_workflow_run,
            sync_global_routing_policy_skill, write_flow_stage_prompt,
        },
    },
    platform::{PreenPaths, validate_safe_slug},
};

#[derive(Debug, Subcommand)]
pub enum ProviderCommands {
    /// 列出已配置的 AI 供应商订阅池、绑定模型及实时额度状态
    List,
    /// 新增或更新一个 AI 供应商订阅/API 池
    Add {
        /// 供应商唯一标识（如 openai-pro, google-ai-pro, deepseek-api）
        id: String,
        /// 显示名称
        #[arg(long)]
        name: String,
        /// 窗口类型：`rolling`（滚动窗口）| `monthly`（月度）| `payg`（按量 API）
        #[arg(long, default_value = "rolling")]
        window: String,
        /// 滚动窗口小时数（如 5 或 24）
        #[arg(long, default_value_t = 5)]
        hours: u32,
        /// 绑定可调用该供应商的本机 CLI 客户端（逗号分隔，如 codex,omp,opencode）
        #[arg(long, value_delimiter = ',')]
        agents: Vec<String>,
        /// 可选本地合规额度探针命令（输出 JSON `{"remaining_pct": 80}`）
        #[arg(long)]
        probe: Option<String>,
    },
    /// 移除已配置的供应商（同步清理关联模型定义）
    Remove { id: String },
    /// 在指定供应商下登记或更新模型及角色权重
    AddModel {
        /// 模型标识（如 gpt-5, claude-sonnet-4-5, deepseek/deepseek-chat）
        id: String,
        /// 所属供应商 ID
        #[arg(long)]
        provider: String,
        /// 可选模型展示名称
        #[arg(long)]
        name: Option<String>,
        /// 适用角色标签（逗号分隔，如 fast,design,code,review）
        #[arg(long, value_delimiter = ',')]
        roles: Vec<String>,
        /// 基准路由权重（1–100，默认 80）
        #[arg(long, default_value_t = 80)]
        priority: u16,
        /// 偏好调用客户端（逗号分隔，如 codex,omp,claude）
        #[arg(long, value_delimiter = ',')]
        agents: Vec<String>,
    },
    /// 移除已登记的模型配置
    RemoveModel { id: String },
}

#[derive(Debug, Subcommand)]
pub enum QuotaCommands {
    /// 查看所有供应商与模型的实时余量、重置倒计时与冷却状态
    Status,
    /// 轻量上报指定供应商的当前余量百分比或健康档位（零守护进程文件锁写入）
    Report {
        /// 供应商 ID（如 google-ai-pro, openai-pro）
        provider: String,
        /// 剩余百分比（如 `68` 或 `68%`）
        #[arg(long)]
        remaining: Option<String>,
        /// 健康档位：`healthy` | `low` | `exhausted` | `unknown`
        #[arg(long)]
        level: Option<String>,
        /// 距离下次重置剩余时长（如 `4h`, `2h30m`）
        #[arg(long)]
        resets_in: Option<String>,
        /// 下次重置的精确 RFC3339 时间戳（如 `2026-12-17T20:00:00Z`）
        #[arg(long)]
        resets_at: Option<String>,
        /// 备注原因
        #[arg(long)]
        reason: Option<String>,
    },
    /// 标记单个模型或整个供应商进入限流冷却期（自动避让切换热备模型）
    Cooldown {
        /// 指定冷却单个模型 ID（与 `--provider` 二选一）
        #[arg(long)]
        model: Option<String>,
        /// 指定冷却整个供应商 ID（与 `--model` 二选一）
        #[arg(long)]
        provider: Option<String>,
        /// 冷却持续时间（如 `30m`, `2h`, `90s`，默认 `30m`）
        #[arg(long = "for", default_value = "30m")]
        duration: String,
        /// 触发原因（如 `429 rate limit`）
        #[arg(long)]
        reason: Option<String>,
    },
    /// 解除指定模型或供应商的冷却 / 耗尽状态
    Clear {
        /// 模型 ID 或供应商 ID
        target: String,
    },
    /// 从标准输入批量导入供应商额度 JSON 映射（方便外部 Bun/Shell 脚本一次性同步多家订阅）
    Import {
        #[arg(long)]
        stdin: bool,
    },
    /// 执行供应商配置的本地 `probe_command` 刷新实时额度
    Refresh {
        /// 可选：仅刷新单个供应商 ID
        provider: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum RouteCommands {
    /// 按角色（如 `fast`, `design`, `code`, `review`）确定性选出当前本机可用且未冷却的最优 Agent 与模型
    Pick {
        /// 角色标识（如 fast, design, code, review）
        #[arg(long, default_value = "code")]
        role: String,
    },
    /// 列出所有已配置的角色路由梯队及各角色的实时胜出候选
    List,
    /// 生成或更新跨客户端通用的 `~/.agents/skills/preen-routing-policy/SKILL.md` 路由守则技能
    SyncSkill,
    /// 新增或更新一个语义路由角色（如 fast, design, code, review）
    SetRole {
        /// 角色标识（如 fast, design, code, review）
        role: String,
        /// 角色职责说明
        #[arg(long, default_value = "")]
        description: String,
        /// 意图匹配关键词（逗号分隔）
        #[arg(long, value_delimiter = ',')]
        intents: Vec<String>,
    },
    /// 移除一个语义路由角色
    RemoveRole { role: String },
    /// 向指定角色的降级梯队末尾追加一条 `(agent, model, provider)` 候选规则
    AddCandidate {
        /// 目标角色标识
        role: String,
        /// 调用客户端标识（如 codex, omp, claude, antigravity, opencode, gemini, kimi）
        #[arg(long)]
        agent: String,
        /// 可选指定模型标识
        #[arg(long)]
        model: Option<String>,
        /// 可选指定供应商 ID
        #[arg(long)]
        provider: Option<String>,
    },
    /// 按序号（从 1 开始）移除角色降级梯队中的某条候选规则
    RemoveCandidate {
        role: String,
        /// 候选顺位序号（从 1 开始）
        #[arg(long)]
        index: usize,
    },
    /// 设置或清空指定 Agent 的全局启动参数（跨所有角色与固定阶段生效，传 `[]` 清除）
    SetAgentArgs {
        /// 目标 Agent 标识（如 kimi-cli, codex, claude-code）
        #[arg(long)]
        agent: String,
        /// 启动参数 JSON 字符串数组（如 `'["--auto"]'`；传 `'[]'` 清除）
        #[arg(long = "args-json")]
        args_json: String,
    },
    /// 查询指定 Agent 的全局启动参数（只读，不修改配置文件）
    GetAgentArgs {
        /// 目标 Agent 标识（如 kimi-cli, codex, claude-code）
        #[arg(long)]
        agent: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum FlowCommands {
    /// 列出 `~/.agents/workflows/` 中的工作流定义及客户端挂载状态
    List,
    /// 查看单条工作流的完整结构化定义（含全部阶段、门禁契约与已启用客户端）
    Show {
        /// 工作流 ID
        id: String,
    },
    /// 通过结构化 JSON（或 TOML）数据直接创建或更新完整的多阶段工作流，并自动重编译已挂载客户端
    Set {
        /// 直接传入工作流 JSON（或 TOML）定义字符串（与 `--stdin` 二选一）
        #[arg(long)]
        data: Option<String>,
        /// 从标准输入读取工作流 JSON（或 TOML）定义
        #[arg(long)]
        stdin: bool,
        /// 保存后立即编译挂载至指定客户端（如 `detected` 或 `claude,codex,opencode`；不传则自动刷新已有挂载客户端）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 在 `~/.agents/workflows/` 中新建一个干净的工作流骨架定义（`.toml`）
    New {
        /// 工作流唯一标识（如 my-delivery-flow）
        id: String,
        /// 工作流名称（默认使用 id）
        #[arg(long, default_value = "")]
        name: String,
        /// 工作流说明
        #[arg(long, default_value = "")]
        description: String,
        /// 标签（逗号分隔）
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
    },
    /// 导入外部工作流 `.toml` 文件至 `~/.agents/workflows/`
    Import {
        /// 本地 `.toml` 工作流文件路径
        path: PathBuf,
    },
    /// 移除工作流（自动从已挂载客户端卸载触发入口，并删除 `~/.agents/workflows/<id>.toml`）
    Remove {
        /// 工作流 ID
        id: String,
    },
    /// 在指定客户端上编译并启用 Sidecar Protocol 触发入口（`.toml` / `.md` / `SKILL.md`）
    Enable {
        /// 工作流 ID（如 spec-driven-dev）
        id: String,
        /// 目标客户端（如 `detected`, `claude,codex,gemini,kimi,opencode,antigravity,cursor`）
        #[arg(long)]
        agent: String,
    },
    /// 从指定客户端卸载已编译的工作流入口
    Disable {
        id: String,
        #[arg(long)]
        agent: String,
    },
    /// 在当前工作区启动一个确定性阶段工作流实例（状态持久化于 `.preen/flow/<slug>/state.json`）
    Start {
        /// 工作流模板 ID（如 spec-driven-dev）
        workflow: String,
        /// 本次任务实例短标识（如 `user-export`）
        #[arg(long)]
        slug: String,
        /// 任务需求描述
        #[arg(long)]
        task: String,
        /// 状态与锁所在项目目录（默认当前工作目录）
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// 宿主独立 worktree 的产物目录；默认与 `--cwd` 相同
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
    },
    /// 用可信原版定义绑定旧实例或恢复丢失的同版本快照
    Pin {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        from: PathBuf,
    },
    /// 查看指定工作流运行实例的当前阶段、路由选型与门禁状态
    Status {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        /// 校验输入并生成或刷新当前阶段提示词
        #[arg(long)]
        write_prompt: bool,
    },
    /// 输出当前阶段提示词路径；`--write` 会校验输入并原子生成提示词
    Prompt {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        #[arg(long)]
        write: bool,
    },
    /// 校验产物与命令门禁并推进；`--skip-checks` 仅供已由外部 CI/宿主完成验证的流程
    Next {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        /// 跳过 `check_command`，不跳过输入、输出或 SHA-256 门禁
        #[arg(long)]
        skip_checks: bool,
    },
    /// 原生蜂群任务管理（只读分析、并行建议、尝试视图、汇总与旁路事件记录）
    Task {
        #[command(subcommand)]
        action: FlowTaskCommands,
    },
    /// 原生验证快照（只读采集、差异比较、旁路证据记录与结果/新鲜度分列评估）
    Snapshot {
        #[command(subcommand)]
        action: FlowSnapshotCommands,
    },
    /// 构建主控（Host）或执行者（Worker）分离的阶段上下文，支持 Worker 提示词旁路导出
    Context {
        /// 工作流模板 ID（与 `--workflow-file` 必须恰好传一个）
        #[arg(long)]
        workflow: Option<String>,
        /// 工作流定义文件路径（JSON 或 TOML）
        #[arg(long)]
        workflow_file: Option<PathBuf>,
        /// 目标阶段 ID
        #[arg(long)]
        stage: String,
        /// 上下文受众：host 或 worker
        #[arg(long)]
        audience: String,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long, default_value = "1")]
        visit: u32,
        #[arg(long)]
        task_id: Option<String>,
        #[arg(long, default_value = "1")]
        attempt: u32,
        #[arg(long)]
        model: Option<String>,
        /// 指令深度：brief、guided 或 detailed（Worker 默认 detailed）
        #[arg(long)]
        depth: Option<String>,
        #[arg(long)]
        brief: Option<String>,
        #[arg(long)]
        brief_file: Option<PathBuf>,
        #[arg(long)]
        retry_reason: Option<String>,
        #[arg(long)]
        previous_brief_ref: Option<String>,
        #[arg(long = "contract")]
        contract: Vec<String>,
        #[arg(long)]
        input_json: Option<PathBuf>,
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        max_input_tokens: Option<usize>,
        #[arg(long)]
        reserve_tokens: Option<usize>,
        #[arg(long)]
        planning_unknown: bool,
        /// 将 Worker 提示词非破坏导出至 artifact_root（仅 audience=worker）
        #[arg(long)]
        export: bool,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
    },
    /// 编译工作流为轻量 L0/L1/L2 入口，或预览/安全应用受管挂载（渐进加载）
    Compile {
        /// 工作流模板 ID（与 `--workflow-file` 必须恰好传一个）
        #[arg(long)]
        workflow: Option<String>,
        /// 工作流定义文件路径（JSON 或 TOML）
        #[arg(long)]
        workflow_file: Option<PathBuf>,
        /// 目标客户端（逗号分隔；单次渲染默认 claude 且仅支持一个，preview/apply 默认取配置中的 agents）
        #[arg(long)]
        agent: Option<String>,
        /// 编译层级：compact、summary、detail 或 full（单次渲染默认 compact；preview/apply 默认保留各客户端已配置模式）
        #[arg(long)]
        level: Option<String>,
        /// 目标阶段 ID（level 为 summary 或 detail 时必填）
        #[arg(long)]
        stage: Option<String>,
        /// 上一次 summary 的 context_hash（命中时省略正文）
        #[arg(long)]
        previous_hash: Option<String>,
        /// 输出语言：zh 或 en（兼容 zh-CN、en-US）
        #[arg(long, default_value = "zh")]
        lang: String,
        /// 只读预览受管挂载计划与差异（不写入）
        #[arg(long, conflicts_with = "apply")]
        preview: bool,
        /// 在注册表锁内安全写入受管挂载（与 `--preview` 互斥）
        #[arg(long)]
        apply: bool,
        /// 将目标客户端挂载模式回退为 full（单次渲染时等价于 `--level full`）
        #[arg(long)]
        fallback_full: bool,
        /// 在文本输出中附带预算摘要（compile_workflow 默认已返回 budget 字段）
        #[arg(long)]
        budget: bool,
        /// 外部 tokenizer 名称（仅作实测元数据记录）
        #[arg(long)]
        tokenizer: Option<String>,
        /// 外部 tokenizer 版本
        #[arg(long)]
        tokenizer_version: Option<String>,
        /// 外部实测 L0 Token 数
        #[arg(long)]
        token_count: Option<usize>,
        /// 外部实测 full Token 数
        #[arg(long)]
        full_token_count: Option<usize>,
        /// 声明客户端不支持渐进加载（L2 降级输出局部摘要）
        #[arg(long)]
        no_progressive: bool,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long, default_value = "1")]
        visit: u32,
        #[arg(long)]
        task_id: Option<String>,
        #[arg(long, default_value = "1")]
        attempt: u32,
        #[arg(long)]
        model: Option<String>,
        /// 指令深度：brief、guided 或 detailed（默认 detailed）
        #[arg(long)]
        depth: Option<String>,
        #[arg(long)]
        brief: Option<String>,
        #[arg(long)]
        brief_file: Option<PathBuf>,
        #[arg(long = "contract")]
        contract: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum FlowSnapshotCommands {
    /// 只读采集文件树快照（不触碰 Git index，不推断作者）
    Capture {
        #[arg(long)]
        point: String,
        #[arg(long = "root")]
        root: Vec<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        snapshot_id: Option<String>,
        #[arg(long)]
        workspace_id: Option<String>,
        #[arg(long, default_value = "v1")]
        scope_version: String,
        #[arg(long = "include")]
        include: Vec<String>,
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        #[arg(long)]
        max_file_bytes: Option<u64>,
        #[arg(long)]
        max_files: Option<usize>,
        #[arg(long)]
        max_total_bytes: Option<u64>,
        #[arg(long)]
        manifest_ref: Option<String>,
        #[arg(long = "write-set")]
        write_set: Vec<PathBuf>,
        #[arg(long)]
        tasks_file: Option<PathBuf>,
        #[arg(long)]
        baseline: Option<String>,
        #[arg(long)]
        save: bool,
        #[arg(long)]
        record_event: bool,
        #[arg(long, default_value = "preen-cli")]
        source_id: String,
        #[arg(long)]
        event_id: Option<String>,
    },
    /// 比较两个或多个根的快照差异
    Diff {
        #[arg(long = "from", required = true)]
        from: Vec<String>,
        #[arg(long = "to", required = true)]
        to: Vec<String>,
        #[arg(long)]
        baseline: Option<String>,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long = "write-set")]
        write_set: Vec<PathBuf>,
        #[arg(long)]
        tasks_file: Option<PathBuf>,
        #[arg(long)]
        evidence: Option<PathBuf>,
    },
    /// 记录旁路快照/验证事件（不可变、去重、冲突不覆盖）
    Record {
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        event: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        stdin: bool,
    },
    /// 评估验证结果与新鲜度（只读，旧 stamp 不提升为 current）
    Status {
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        baseline: Option<String>,
        #[arg(long)]
        before: Option<String>,
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        r#final: Option<String>,
        #[arg(long)]
        evidence: Option<PathBuf>,
        #[arg(long)]
        contract_digest: Option<String>,
        #[arg(long)]
        root_id: Option<String>,
        #[arg(long)]
        workspace_id: Option<String>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        #[arg(long)]
        live: bool,
        #[arg(long = "root")]
        root: Vec<String>,
        #[arg(long = "include")]
        include: Vec<String>,
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        #[arg(long)]
        max_file_bytes: Option<u64>,
        #[arg(long)]
        max_files: Option<usize>,
        #[arg(long)]
        max_total_bytes: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum FlowTaskCommands {
    /// 规范化任务计划、分析图异常并给出并行批次建议（纯建议，不审批）
    Plan {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        #[arg(long)]
        previous: Option<PathBuf>,
        #[arg(long)]
        previous_rev: Option<u64>,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        plan_rev: Option<u64>,
        #[arg(long)]
        save: bool,
        #[arg(long, default_value = "std")]
        mode: String,
        #[arg(long)]
        slots: Option<usize>,
        #[arg(long)]
        max_parallel: Option<usize>,
        #[arg(long = "model-cap")]
        model_cap: Vec<String>,
        #[arg(long = "account-cap")]
        account_cap: Vec<String>,
        #[arg(long = "model-account")]
        model_account: Vec<String>,
        #[arg(long, default_value_t = 0)]
        active: usize,
        #[arg(long, value_delimiter = ',')]
        completed: Vec<String>,
    },
    /// 查看任务与尝试派生视图（兼容事件与旧回执，纯只读）
    List {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        previous: Option<PathBuf>,
        #[arg(long)]
        previous_rev: Option<u64>,
        #[arg(long, default_value_t = 3)]
        max_retries: u32,
    },
    /// 基于当前证据计算可派发候选（严格只读，不隐含领取）
    Ready {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long = "selected")]
        selected: Vec<String>,
        #[arg(long, default_value = "std")]
        mode: String,
        #[arg(long)]
        slots: Option<usize>,
        #[arg(long)]
        max_parallel: Option<usize>,
        #[arg(long = "model-cap")]
        model_cap: Vec<String>,
        #[arg(long = "account-cap")]
        account_cap: Vec<String>,
        #[arg(long = "model-account")]
        model_account: Vec<String>,
        #[arg(long, default_value_t = 0)]
        active: usize,
    },
    /// 汇总回执、缺失、越界写入、文件冲突与多尝试歧义
    Join {
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        stdin: bool,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        artifact_dir: Option<PathBuf>,
        #[arg(long)]
        run_id: Option<String>,
        #[arg(long)]
        join_file: Option<PathBuf>,
        #[arg(long = "selected")]
        selected: Vec<String>,
        #[arg(long)]
        test_focus: Option<String>,
        #[arg(long)]
        integrated_workspace: Option<String>,
        #[arg(long, default_value = "cli")]
        source_id: String,
        #[arg(long)]
        event_id: Option<String>,
        #[arg(long)]
        record: bool,
        #[arg(long)]
        previous: Option<PathBuf>,
        #[arg(long)]
        previous_rev: Option<u64>,
    },
    /// 记录不可变任务事件（同内容去重，异内容报冲突并保留原件）
    Record {
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        event: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long)]
        stdin: bool,
    },
}

pub fn run_provider_command(
    as_json: bool,
    paths: &PreenPaths,
    config: &mut PreenConfig,
    action: ProviderCommands,
) -> Result<()> {
    match action {
        ProviderCommands::List => {
            let quota = QuotaLedger::load_or_default(paths)?;
            let now = Utc::now();
            let rows: Vec<_> = config
                .providers
                .iter()
                .map(|(id, pcfg)| {
                    let qstate = quota.providers.get(id).cloned().unwrap_or_default();
                    let provider_models: Vec<_> = config
                        .models
                        .iter()
                        .filter(|(_, m)| m.provider == *id)
                        .map(|(mid, m)| {
                            let cd = quota
                                .models
                                .get(mid)
                                .and_then(|ms| ms.cooldown_until)
                                .and_then(|u| format_countdown(u, now));
                            json!({
                                "id": mid,
                                "roles": m.roles,
                                "priority": m.priority,
                                "enabled": m.enabled,
                                "cooldown_remaining": cd,
                            })
                        })
                        .collect();
                    json!({
                        "id": id,
                        "name": pcfg.name,
                        "window_kind": pcfg.window_kind,
                        "window_hours": pcfg.window_hours,
                        "enabled": pcfg.enabled,
                        "bound_agents": pcfg.bound_agents,
                        "quota": qstate,
                        "cooldown_remaining": qstate.cooldown_until.and_then(|u| format_countdown(u, now)),
                        "reset_remaining": qstate.reset_at.and_then(|r| format_countdown(r, now)),
                        "models": provider_models,
                    })
                })
                .collect();

            if as_json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty() {
                println!("当前尚未配置任何供应商（可通过 `preen provider add` 添加）。");
            } else {
                for row in &rows {
                    let id = row["id"].as_str().unwrap_or("");
                    let name = row["name"].as_str().unwrap_or("");
                    let lvl = row["quota"]["level"].as_str().unwrap_or("unknown");
                    let pct = row["quota"]["remaining_pct"]
                        .as_u64()
                        .map(|p| format!(" {p}%"))
                        .unwrap_or_default();
                    let cd = row["cooldown_remaining"]
                        .as_str()
                        .map(|c| format!(" · ❄ 冷却剩 {c}"))
                        .unwrap_or_default();
                    let mcnt = row["models"].as_array().map(|a| a.len()).unwrap_or(0);
                    println!(
                        "• {:<16} {:<16} [{}{}{} · {} 模型]",
                        id, name, lvl, pct, cd, mcnt
                    );
                }
            }
        }
        ProviderCommands::Add {
            id,
            name,
            window,
            hours,
            agents,
            probe,
        } => {
            validate_safe_slug(&id)?;
            let window_kind = window.parse::<QuotaWindowKind>()?;
            let mut bound_agents = BTreeSet::new();
            for a in agents {
                let parsed = ManagedAgentId::from_cli_name(&a)
                    .with_context(|| format!("未知 Agent 标识 `{a}`"))?;
                bound_agents.insert(parsed);
            }
            config.providers.insert(
                id.clone(),
                ProviderConfig {
                    name: name.clone(),
                    window_kind,
                    window_hours: hours.max(1),
                    bound_agents,
                    probe_command: probe.filter(|s| !s.trim().is_empty()),
                    enabled: true,
                    notes: None,
                },
            );
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "upserted", "id": id}))?
                );
            } else {
                println!("已保存供应商 `{id}` ({name})。");
            }
        }
        ProviderCommands::Remove { id } => {
            if config.providers.remove(&id).is_none() {
                bail!("未找到供应商 `{id}`");
            }
            config.models.retain(|_, m| m.provider != id);
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "removed", "id": id}))?
                );
            } else {
                println!("已移除供应商 `{id}` 及其关联模型。");
            }
        }
        ProviderCommands::AddModel {
            id,
            provider,
            name,
            roles,
            priority,
            agents,
        } => {
            validate_model_id(&id)?;
            if !config.providers.contains_key(&provider) {
                bail!("未找到所属供应商 `{provider}`（请先通过 `preen provider add` 创建供应商）");
            }
            let mut preferred_agents = Vec::new();
            for a in agents {
                let parsed = ManagedAgentId::from_cli_name(&a)
                    .with_context(|| format!("未知 Agent 标识 `{a}`"))?;
                if !preferred_agents.contains(&parsed) {
                    preferred_agents.push(parsed);
                }
            }
            let clean_roles: Vec<String> = roles
                .into_iter()
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty())
                .collect();
            config.models.insert(
                id.clone(),
                ModelConfig {
                    provider: provider.clone(),
                    display_name: name.filter(|s| !s.trim().is_empty()),
                    roles: clean_roles,
                    priority: priority.clamp(1, 100),
                    preferred_agents,
                    enabled: true,
                },
            );
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "upserted",
                        "id": id,
                        "provider": provider,
                    }))?
                );
            } else {
                println!("已登记模型 `{id}`（供应商：`{provider}`）。");
            }
        }
        ProviderCommands::RemoveModel { id } => {
            if config.models.remove(&id).is_none() {
                bail!("未找到模型 `{id}`");
            }
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "removed", "id": id}))?
                );
            } else {
                println!("已移除模型 `{id}`。");
            }
        }
    }
    Ok(())
}

pub fn run_quota_command(
    as_json: bool,
    paths: &PreenPaths,
    config: &PreenConfig,
    action: QuotaCommands,
) -> Result<()> {
    match action {
        QuotaCommands::Status => {
            let quota = QuotaLedger::load_or_default(paths)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&quota)?);
            } else if quota.providers.is_empty() && quota.models.is_empty() {
                println!("当前无活跃额度限制或冷却记录（所有已配置供应商均按正常可用处理）。");
            } else {
                let now = Utc::now();
                for (pid, st) in &quota.providers {
                    let pct = st
                        .remaining_pct
                        .map(|p| format!(" ({p}%)"))
                        .unwrap_or_default();
                    let cd = st
                        .cooldown_until
                        .and_then(|u| format_countdown(u, now))
                        .map(|c| format!(" · 冷却剩 {c}"))
                        .unwrap_or_default();
                    let rst = st
                        .reset_at
                        .and_then(|r| format_countdown(r, now))
                        .map(|c| format!(" · {c} 后重置"))
                        .unwrap_or_default();
                    println!("• [供应商] {:<18} {}{}{}{}", pid, st.level, pct, cd, rst);
                }
                for (mid, ms) in &quota.models {
                    let cd = ms
                        .cooldown_until
                        .and_then(|u| format_countdown(u, now))
                        .unwrap_or_else(|| "已过期".into());
                    println!(
                        "• [单模型] {:<18} ❄ 冷却剩 {} ({})",
                        mid,
                        cd,
                        ms.reason.as_deref().unwrap_or("rate limit")
                    );
                }
            }
        }
        QuotaCommands::Report {
            provider,
            remaining,
            level,
            resets_in,
            resets_at,
            reason,
        } => {
            validate_safe_slug(&provider)?;
            if !config.providers.is_empty() && !config.providers.contains_key(&provider) {
                bail!("未知供应商 `{provider}`（请先运行 `preen provider list` 核对已注册供应商）");
            }
            let now = Utc::now();
            let pct = match remaining {
                Some(raw) => {
                    let clean = raw.trim().trim_end_matches('%').trim();
                    let val: u8 = clean
                        .parse()
                        .with_context(|| format!("无效的百分比数值 `{raw}`"))?;
                    Some(val.min(100))
                }
                None => None,
            };
            let lvl = match level {
                Some(s) => Some(s.parse::<QuotaHealthLevel>()?),
                None => None,
            };
            let reset_dt = if let Some(iso) = resets_at {
                Some(
                    DateTime::parse_from_rfc3339(iso.trim())
                        .with_context(|| format!("无效的 RFC3339 时间 `{iso}`"))?
                        .with_timezone(&Utc),
                )
            } else if let Some(dur_s) = resets_in {
                Some(now + parse_compact_duration(&dur_s)?)
            } else {
                None
            };

            let updated = QuotaLedger::update_locked(paths, |ledger| {
                ledger.report_provider_quota(&provider, lvl, pct, reset_dt, reason, now)
            })?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "reported",
                        "provider": provider,
                        "quota": updated,
                    }))?
                );
            } else {
                println!(
                    "✓ 已更新供应商 `{provider}` 额度状态：{}{}",
                    updated.level,
                    updated
                        .remaining_pct
                        .map(|p| format!(" (余量 {p}%)"))
                        .unwrap_or_default()
                );
            }
        }
        QuotaCommands::Cooldown {
            model,
            provider,
            duration,
            reason,
        } => {
            if model.is_none() && provider.is_none() {
                bail!("请通过 `--model <id>` 或 `--provider <id>` 指定冷却目标");
            }
            if let Some(ref mid) = model {
                validate_model_id(mid)?;
                if !config.models.is_empty() && !config.models.contains_key(mid) {
                    bail!("未知模型 `{mid}`（请先运行 `preen provider list` 核对已注册模型）");
                }
            }
            if let Some(ref pid) = provider {
                validate_safe_slug(pid)?;
                if !config.providers.is_empty() && !config.providers.contains_key(pid) {
                    bail!("未知供应商 `{pid}`（请先运行 `preen provider list` 核对已注册供应商）");
                }
            }
            let dur = parse_compact_duration(&duration)?;
            let now = Utc::now();
            let until = QuotaLedger::update_locked(paths, |ledger| {
                if let Some(ref mid) = model {
                    ledger.set_model_cooldown(mid, dur, reason.clone(), now)
                } else {
                    ledger.set_provider_cooldown(
                        provider.as_deref().unwrap(),
                        dur,
                        reason.clone(),
                        now,
                    )
                }
            })?;
            let target_label = model.as_deref().or(provider.as_deref()).unwrap_or_default();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "cooldown_set",
                        "target": target_label,
                        "cooldown_until": until,
                    }))?
                );
            } else {
                println!("❄ 已标记 `{target_label}` 冷却 {duration}（至 {until}）。");
            }
        }
        QuotaCommands::Clear { target } => {
            let now = Utc::now();
            let cleared =
                QuotaLedger::update_locked(
                    paths,
                    |ledger| Ok(ledger.clear_cooldown(&target, now)),
                )?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": if cleared { "cleared" } else { "unchanged" },
                        "target": target,
                    }))?
                );
            } else if cleared {
                println!("✓ 已解除 `{target}` 的冷却/耗尽限制。");
            } else {
                println!("• `{target}` 当前未处于冷却状态。");
            }
        }
        QuotaCommands::Import { stdin } => {
            if !stdin {
                bail!("请传入 `--stdin` 从标准输入导入 JSON 映射");
            }
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            let batch: BTreeMap<String, ProbeJsonPayload> = serde_json::from_str(buf.trim())
                .context(
                    "解析 stdin JSON 失败（期望 `{\"openai-pro\": {\"remaining_pct\": 80}}`）",
                )?;
            let now = Utc::now();
            let count = batch.len();
            QuotaLedger::update_locked(paths, |ledger| {
                for (pid, item) in batch {
                    let lvl = match item.level.as_deref() {
                        Some(s) => Some(s.parse::<QuotaHealthLevel>()?),
                        None => None,
                    };
                    let reset_at = match (item.reset_at, item.resets_in.as_deref()) {
                        (Some(dt), _) => Some(dt),
                        (None, Some(d)) => Some(now + parse_compact_duration(d)?),
                        (None, None) => None,
                    };
                    ledger.report_provider_quota(
                        &pid,
                        lvl,
                        item.remaining_pct,
                        reset_at,
                        item.reason,
                        now,
                    )?;
                }
                Ok(())
            })?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "imported", "count": count}))?
                );
            } else {
                println!("✓ 已批量导入 {count} 项供应商额度记录。");
            }
        }
        QuotaCommands::Refresh { provider } => {
            let targets: Vec<(String, String)> = match provider {
                Some(pid) => {
                    let pcfg = config
                        .providers
                        .get(&pid)
                        .with_context(|| format!("未找到供应商 `{pid}`"))?;
                    let cmd = pcfg
                        .probe_command
                        .clone()
                        .with_context(|| format!("供应商 `{pid}` 未配置 probe_command"))?;
                    vec![(pid, cmd)]
                }
                None => config
                    .providers
                    .iter()
                    .filter_map(|(k, v)| v.probe_command.as_ref().map(|c| (k.clone(), c.clone())))
                    .collect(),
            };
            let mut results = Vec::new();
            let mut any_failed = false;
            for (pid, cmd) in targets {
                match run_provider_probe_command(paths, &pid, &cmd, Duration::from_secs(8)) {
                    Ok(st) => results.push(json!({"provider": pid, "ok": true, "quota": st})),
                    Err(e) => {
                        any_failed = true;
                        results.push(json!({"provider": pid, "ok": false, "error": e.to_string()}));
                    }
                }
            }
            if as_json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else if results.is_empty() {
                println!("当前没有配置了本地 `probe_command` 的供应商。");
            } else {
                for r in &results {
                    let pid = r["provider"].as_str().unwrap_or("");
                    if r["ok"].as_bool() == Some(true) {
                        println!("✓ `{pid}` 探针刷新成功");
                    } else {
                        println!("✗ `{pid}` 探针失败：{}", r["error"].as_str().unwrap_or(""));
                    }
                }
            }
            if any_failed {
                return Err(crate::cli::SilentExitError(1).into());
            }
        }
    }
    Ok(())
}

pub fn run_route_command(
    as_json: bool,
    paths: &PreenPaths,
    config: &mut PreenConfig,
    action: RouteCommands,
) -> Result<()> {
    let quota = QuotaLedger::load_or_default(paths)?;
    let inv = scan_agent_presence_fast(paths);
    let now = Utc::now();

    let (eff_prov, eff_models, eff_routing) = (
        config.providers.clone(),
        config.models.clone(),
        config.routing.clone(),
    );

    match action {
        RouteCommands::Pick { role } => {
            let route = resolve_role_route(
                &role,
                &eff_prov,
                &eff_models,
                &eff_routing,
                &quota,
                &inv,
                now,
            )?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&route)?);
            } else {
                println!(
                    "✓ [{}] -> {} · 模型: {}（得分 {} · {}）",
                    route.role,
                    route.agent.display_name(),
                    route.model.as_deref().unwrap_or("默认模型"),
                    route.effective_score,
                    route.reason
                );
            }
        }
        RouteCommands::List => {
            let mut out = Vec::new();
            for role_id in eff_routing.roles.keys() {
                let resolved = resolve_role_route(
                    role_id,
                    &eff_prov,
                    &eff_models,
                    &eff_routing,
                    &quota,
                    &inv,
                    now,
                )
                .ok();
                out.push(json!({
                    "role": role_id,
                    "description": eff_routing.roles[role_id].description,
                    "winner": resolved,
                }));
            }
            if as_json {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                for item in &out {
                    let r = item["role"].as_str().unwrap_or("");
                    let desc = item["description"].as_str().unwrap_or("");
                    if let Some(w) = item.get("winner").filter(|v| !v.is_null()) {
                        println!(
                            "• {:<10} -> {:<14} ({}) — {}",
                            r,
                            w["agent"].as_str().unwrap_or(""),
                            w["model"].as_str().unwrap_or("default"),
                            desc
                        );
                    } else {
                        println!("• {:<10} -> [无可用本机客户端] — {}", r, desc);
                    }
                }
            }
        }
        RouteCommands::SyncSkill => {
            let md = sync_global_routing_policy_skill(paths, &eff_routing)?;
            let entry = config
                .skills
                .entry("preen-routing-policy".to_string())
                .or_insert_with(|| SkillEntry {
                    source: SkillSource::Local {
                        path: "preen-routing-policy".to_string(),
                    },
                    agents: BTreeSet::new(),
                    universal: true,
                    tags: vec!["preen".into(), "routing".into()],
                    description: Some("Preen 实时角色选路与委派规则技能".to_string()),
                });
            entry.universal = true;
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "synced", "path": md}))?
                );
            } else {
                println!("✓ 已生成并纳管全局路由规则技能：{}", md.display());
            }
        }
        RouteCommands::SetRole {
            role,
            description,
            intents,
        } => {
            validate_safe_slug(&role)?;
            let clean_intents: Vec<String> = intents
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let entry = config.routing.roles.entry(role.clone()).or_default();
            if !description.trim().is_empty() || entry.description.is_empty() {
                entry.description = if description.trim().is_empty() {
                    role.clone()
                } else {
                    description.trim().to_string()
                };
            }
            if !clean_intents.is_empty() {
                entry.match_intents = clean_intents;
            }
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "upserted", "role": role}))?
                );
            } else {
                println!("✓ 已保存路由角色 `{role}`。");
            }
        }
        RouteCommands::RemoveRole { role } => {
            if config.routing.roles.remove(&role).is_none() {
                bail!("未找到路由角色 `{role}`");
            }
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "removed", "role": role}))?
                );
            } else {
                println!("✓ 已移除路由角色 `{role}`。");
            }
        }
        RouteCommands::AddCandidate {
            role,
            agent,
            model,
            provider,
        } => {
            validate_safe_slug(&role)?;
            let parsed_agent = ManagedAgentId::from_cli_name(&agent)
                .with_context(|| format!("未知 Agent 标识 `{agent}`"))?;
            let clean_model = model
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(ref mid) = clean_model {
                validate_model_id(mid)?;
            }
            let clean_provider = provider
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(ref pid) = clean_provider {
                validate_safe_slug(pid)?;
            }
            let cand_cnt =
                {
                    let role_entry =
                        config.routing.roles.entry(role.clone()).or_insert_with(|| {
                            RoutingRoleConfig {
                                description: role.clone(),
                                match_intents: Vec::new(),
                                candidates: Vec::new(),
                            }
                        });
                    role_entry.candidates.push(RoleCandidateRule {
                        agent: parsed_agent,
                        model: clean_model,
                        provider: clean_provider,
                    });
                    role_entry.candidates.len()
                };
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "added_candidate",
                        "role": role,
                        "candidates_count": cand_cnt,
                    }))?
                );
            } else {
                println!(
                    "✓ 已向角色 `{role}` 追加候选 `{}`（当前共 {cand_cnt} 条候选）。",
                    parsed_agent.display_name(),
                );
            }
        }
        RouteCommands::RemoveCandidate { role, index } => {
            let role_entry = config
                .routing
                .roles
                .get_mut(&role)
                .with_context(|| format!("未找到路由角色 `{role}`"))?;
            if index == 0 || index > role_entry.candidates.len() {
                bail!(
                    "候选序号超出范围（1..={}）：{index}",
                    role_entry.candidates.len()
                );
            }
            role_entry.candidates.remove(index - 1);
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "removed_candidate",
                        "role": role,
                        "index": index,
                    }))?
                );
            } else {
                println!("✓ 已移除角色 `{role}` 第 {index} 顺位候选。");
            }
        }
        RouteCommands::SetAgentArgs { agent, args_json } => {
            let parsed_agent = ManagedAgentId::from_cli_name(&agent)
                .with_context(|| format!("未知 Agent 标识 `{agent}`"))?;
            let args: Vec<String> = serde_json::from_str(&args_json)
                .context("解析 `--args-json` 失败：必须为 JSON 字符串数组")?;
            let is_clear = args.is_empty();
            config.routing.set_agent_args(parsed_agent, args)?;
            config.save(paths)?;
            let launch_args = config
                .routing
                .agent_args
                .get(&parsed_agent)
                .cloned()
                .unwrap_or_default();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": if is_clear { "cleared" } else { "updated" },
                        "agent": parsed_agent.as_str(),
                        "launch_args": launch_args,
                    }))?
                );
            } else if is_clear {
                println!(
                    "✓ 已清除 Agent `{}` 的全局启动参数。",
                    parsed_agent.as_str()
                );
            } else {
                println!(
                    "✓ 已保存 Agent `{}` 的全局启动参数（{} 项，跨角色与固定阶段生效）：{}",
                    parsed_agent.as_str(),
                    launch_args.len(),
                    serde_json::to_string(&launch_args)?
                );
            }
        }
        RouteCommands::GetAgentArgs { agent } => {
            let parsed_agent = ManagedAgentId::from_cli_name(&agent)
                .with_context(|| format!("未知 Agent 标识 `{agent}`"))?;
            let launch_args = config
                .routing
                .agent_args
                .get(&parsed_agent)
                .cloned()
                .unwrap_or_default();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "agent": parsed_agent.as_str(),
                        "launch_args": launch_args,
                    }))?
                );
            } else {
                println!("{}", serde_json::to_string_pretty(&launch_args)?);
            }
        }
    }
    Ok(())
}

pub fn run_flow_command(
    as_json: bool,
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    action: FlowCommands,
) -> Result<()> {
    let resolve_cwd = |opt: Option<PathBuf>| -> Result<PathBuf> {
        match opt {
            Some(p) => Ok(p),
            None => env::current_dir().context("无法获取当前工作目录"),
        }
    };

    let ensure_workflow_loaded = |id: &str, cfg: &PreenConfig| -> Result<WorkflowDefinition> {
        load_workflow_definition(paths, id, cfg.workflows.get(id))
            .with_context(|| format!("未在 `~/.agents/workflows/` 中找到工作流 `{id}`"))
    };

    let (eff_prov, eff_models, eff_routing) = (
        config.providers.clone(),
        config.models.clone(),
        config.routing.clone(),
    );

    match action {
        FlowCommands::Task { action } => run_flow_task_command(as_json, action)?,
        FlowCommands::Snapshot { action } => run_flow_snapshot_command(as_json, action)?,
        cmd @ FlowCommands::Context { .. } => {
            run_flow_context_command(as_json, paths, config, cmd)?
        }
        cmd @ FlowCommands::Compile { .. } => {
            run_flow_compile_command(as_json, paths, config, ledger, cmd)?
        }
        FlowCommands::List => {
            let defs = scan_workflows_store(paths);
            let rows: Vec<_> = defs
                .iter()
                .map(|d| {
                    let agents = config
                        .workflows
                        .get(&d.id)
                        .map(|e| e.agents.clone())
                        .unwrap_or_default();
                    json!({
                        "id": d.id,
                        "name": d.name,
                        "description": d.description,
                        "stages_count": d.stages.len(),
                        "agents": agents,
                    })
                })
                .collect();
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty() {
                println!("当前 `~/.agents/workflows/` 中尚未配置任何工作流。");
            } else {
                for r in &rows {
                    println!(
                        "• {:<20} ({} 阶段) — {}",
                        r["id"].as_str().unwrap_or(""),
                        r["stages_count"].as_u64().unwrap_or(0),
                        r["name"].as_str().unwrap_or("")
                    );
                }
            }
        }
        FlowCommands::Show { id } => {
            let def = ensure_workflow_loaded(&id, config)?;
            let agents = config
                .workflows
                .get(&def.id)
                .map(|e| e.agents.clone())
                .unwrap_or_default();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "id": def.id,
                        "name": def.name,
                        "description": def.description,
                        "tags": def.tags,
                        "stages": def.stages,
                        "agents": agents,
                    }))?
                );
            } else {
                println!("Workflow: {} ({})", def.name, def.id);
                println!("Description: {}", def.description);
                println!("Agents: {agents:?}");
                for (idx, st) in def.stages.iter().enumerate() {
                    let route_hint = st
                        .pinned_agent
                        .map(|a| a.as_str().to_string())
                        .or_else(|| st.role.clone().map(|r| format!("role:{r}")))
                        .unwrap_or_else(|| "host".to_string());
                    println!(
                        "  {}. [{}] {} — {} ({})",
                        idx + 1,
                        st.kind.as_str(),
                        st.id,
                        st.title,
                        route_hint
                    );
                }
            }
        }
        FlowCommands::Set { data, stdin, agent } => {
            if data.is_some() && stdin {
                bail!("`--data` 与 `--stdin` 不能同时指定");
            }
            let raw = if let Some(inline) = data {
                inline
            } else if stdin || !io::stdin().is_terminal() {
                let mut buf = String::new();
                io::stdin()
                    .read_to_string(&mut buf)
                    .context("从标准输入读取工作流定义失败")?;
                buf
            } else {
                bail!("请通过 `--data '<json>'` 或 `--stdin` 传入结构化工作流定义");
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                bail!("工作流定义数据不能为空");
            }
            let def: WorkflowDefinition = if let Ok(direct) =
                serde_json::from_str::<WorkflowDefinition>(trimmed)
            {
                direct
            } else if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
                && let Some(inner) = val.get("workflow")
            {
                serde_json::from_value(inner.clone()).context("解析 JSON `workflow` 字段失败")?
            } else {
                toml::from_str::<WorkflowDefinition>(trimmed)
                    .context("解析工作流结构化数据失败（需为合法的工作流 JSON 或 TOML）")?
            };

            let saved = save_workflow_definition(paths, &def)?;
            let detected = inspect_host_agents(paths, config, ledger).detected_agent_set();
            let target_agents: Vec<AgentId> = if let Some(csv) = agent {
                AgentId::parse_list_with_detected(&csv, &detected)?
            } else {
                config
                    .workflows
                    .get(&def.id)
                    .map(|e| e.agents.iter().copied().collect())
                    .unwrap_or_default()
            };

            let mut written_paths = Vec::new();
            if !target_agents.is_empty() {
                let retention = config.settings.backup_retention;
                let reg_entry = config.workflows.entry(def.id.clone()).or_default();
                for target_agent in target_agents {
                    if matches!(target_agent, AgentId::ClaudeDesktop | AgentId::Zed) {
                        continue;
                    }
                    if let Some(p) = set_workflow_agent_enabled(
                        paths,
                        &def,
                        reg_entry,
                        &mut ledger.managed_workflows,
                        retention,
                        target_agent,
                        true,
                    )? {
                        written_paths.push(p);
                    }
                }
                ledger.save(paths)?;
                config.save(paths)?;
            }

            let active_agents = config
                .workflows
                .get(&def.id)
                .map(|e| e.agents.clone())
                .unwrap_or_default();
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "upserted",
                        "id": def.id,
                        "name": def.name,
                        "stages_count": def.stages.len(),
                        "path": saved,
                        "agents": active_agents,
                        "written_paths": written_paths,
                    }))?
                );
            } else {
                println!(
                    "✓ 已保存工作流 `{}`（{} 个阶段，挂载客户端：{:?}）。",
                    def.id,
                    def.stages.len(),
                    active_agents
                );
            }
        }
        FlowCommands::New {
            id,
            name,
            description,
            tags,
        } => {
            let clean_tags: Vec<String> = tags
                .into_iter()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            let target_path = paths.workflows_store_dir().join(format!("{id}.toml"));
            if target_path.exists() {
                bail!("工作流 `{id}` 已存在：{}", target_path.display());
            }
            let def = new_blank_workflow_definition(&id, &name, &description, clean_tags)?;
            let saved = save_workflow_definition(paths, &def)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "created",
                        "id": def.id,
                        "path": saved,
                    }))?
                );
            } else {
                println!("✓ 已创建工作流 `{}`：{}", def.id, saved.display());
            }
        }
        FlowCommands::Import { path } => {
            let (def, saved) = import_workflow_toml_file(paths, &path)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "imported",
                        "id": def.id,
                        "path": saved,
                    }))?
                );
            } else {
                println!("✓ 已导入工作流 `{}`：{}", def.id, saved.display());
            }
        }
        FlowCommands::Remove { id } => {
            let retention = config.settings.backup_retention;
            delete_managed_workflow(
                paths,
                &id,
                &mut config.workflows,
                &mut ledger.managed_workflows,
                retention,
                true,
            )?;
            ledger.save(paths)?;
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({"status": "removed", "id": id}))?
                );
            } else {
                println!("✓ 已卸载并移除工作流 `{id}`。");
            }
        }
        FlowCommands::Enable { id, agent } | FlowCommands::Disable { id, agent } => {
            let is_enable = matches!(std::env::args().nth(2).as_deref(), Some("enable")) || true;
            // Disambiguate cleanly via explicit helper below
            let _ = (id, agent, is_enable);
            unreachable!("handled before")
        }
        FlowCommands::Pin { slug, cwd, from } => {
            let ws = resolve_cwd(cwd)?;
            let def: WorkflowDefinition = toml::from_str(&fs::read_to_string(&from)?)?;
            let hash = pin_run_definition(paths, &ws, &slug, &def)?;
            if as_json {
                println!("{}", json!({"slug":slug,"definition_hash":hash}));
            } else {
                println!("{slug} {hash}");
            }
        }
        FlowCommands::Start {
            workflow,
            slug,
            task,
            cwd,
            artifact_dir,
        } => {
            let ws = resolve_cwd(cwd)?;
            let def = ensure_workflow_loaded(&workflow, config)?;
            cache_run_definition(paths, &def)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = start_workflow_run(
                &ws,
                &def,
                &slug,
                &task,
                artifact_dir.as_deref(),
                &eff_prov,
                &eff_models,
                &eff_routing,
                &quota,
                &inv,
            )?;
            print_flow_dispatch(as_json, &disp)?;
        }
        FlowCommands::Status {
            slug,
            cwd,
            artifact_dir,
            write_prompt,
        } => {
            let ws = resolve_cwd(cwd)?;
            let state = load_flow_run_state(&ws, &slug)?;
            let def = load_run_definition(paths, &state)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = if write_prompt {
                write_flow_stage_prompt(
                    &ws,
                    &def,
                    &slug,
                    artifact_dir.as_deref(),
                    &eff_prov,
                    &eff_models,
                    &eff_routing,
                    &quota,
                    &inv,
                )?
            } else {
                inspect_flow_run(
                    &ws,
                    &def,
                    &slug,
                    artifact_dir.as_deref(),
                    &eff_prov,
                    &eff_models,
                    &eff_routing,
                    &quota,
                    &inv,
                )?
            };
            print_flow_dispatch(as_json, &disp)?;
        }
        FlowCommands::Prompt {
            slug,
            cwd,
            artifact_dir,
            write,
        } => {
            let ws = resolve_cwd(cwd)?;
            let state = load_flow_run_state(&ws, &slug)?;
            let def = load_run_definition(paths, &state)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = if write {
                write_flow_stage_prompt(
                    &ws,
                    &def,
                    &slug,
                    artifact_dir.as_deref(),
                    &eff_prov,
                    &eff_models,
                    &eff_routing,
                    &quota,
                    &inv,
                )?
            } else {
                inspect_flow_run(
                    &ws,
                    &def,
                    &slug,
                    artifact_dir.as_deref(),
                    &eff_prov,
                    &eff_models,
                    &eff_routing,
                    &quota,
                    &inv,
                )?
            };
            print_flow_dispatch(as_json, &disp)?;
        }
        FlowCommands::Next {
            slug,
            cwd,
            artifact_dir,
            skip_checks,
        } => {
            let ws = resolve_cwd(cwd)?;
            let prev = load_flow_run_state(&ws, &slug)?;
            let def = load_run_definition(paths, &prev)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = advance_workflow_run(
                paths,
                &ws,
                &def,
                &slug,
                artifact_dir.as_deref(),
                skip_checks,
                &eff_prov,
                &eff_models,
                &eff_routing,
                &quota,
                &inv,
            )?;
            print_flow_dispatch(as_json, &disp)?;
        }
    }
    Ok(())
}

pub fn toggle_flow_clients_cli(
    as_json: bool,
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    id: &str,
    agent_csv: &str,
    enabled: bool,
) -> Result<()> {
    let def = load_workflow_definition(paths, id, config.workflows.get(id))
        .with_context(|| format!("未在 `~/.agents/workflows/` 中找到工作流 `{id}`"))?;

    let detected = inspect_host_agents(paths, config, ledger).detected_agent_set();
    let targets = AgentId::parse_list_with_detected(agent_csv, &detected)?;
    let retention = config.settings.backup_retention;
    let reg_entry = config.workflows.entry(id.to_string()).or_default();

    let mut written_paths = Vec::new();
    for target_agent in targets {
        if matches!(target_agent, AgentId::ClaudeDesktop | AgentId::Zed) {
            continue;
        }
        if let Some(p) = set_workflow_agent_enabled(
            paths,
            &def,
            reg_entry,
            &mut ledger.managed_workflows,
            retention,
            target_agent,
            enabled,
        )? {
            written_paths.push(p);
        }
    }
    ledger.save(paths)?;
    config.save(paths)?;

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status": if enabled { "enabled" } else { "disabled" },
                "id": id,
                "agents": config.workflows[id].agents,
                "written_paths": written_paths,
            }))?
        );
    } else {
        println!(
            "✓ 工作流 `{id}` 已{}（当前挂载客户端：{:?}）。",
            if enabled {
                "编译挂载"
            } else {
                "卸载停用"
            },
            config.workflows[id].agents
        );
    }
    Ok(())
}

fn print_flow_dispatch(
    as_json: bool,
    disp: &crate::core::workflow::FlowStepDispatch,
) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(disp)?);
    } else {
        println!(
            "▶ 工作流 `{}` [实例: {}] — 状态: {:?} · 阶段 {}/{}: {} (`{}`)",
            disp.workflow_id,
            disp.slug,
            disp.status,
            disp.stage_index + 1,
            disp.total_stages,
            disp.stage_title,
            disp.stage_id
        );
        println!("  执行模式: {}", disp.execution_mode);
        if !disp.execution_guidance.is_empty() {
            println!("  {}", disp.execution_guidance);
        }
        if let Some(r) = &disp.resolved_route {
            println!(
                "  路由裁决: {} · 模型: {}{}",
                r.agent.display_name(),
                r.model.as_deref().unwrap_or("默认"),
                if r.cooled {
                    " · 冷却兜底，禁止重试自旋"
                } else {
                    ""
                }
            );
        }
        if let Some(prompt) = &disp.prompt_file {
            println!("  提示词文件: {}", prompt.display());
        }
        if let Some(error) = &disp.route_error {
            println!("  ⚠ 路由错误: {error}");
        }
        if let Some(blocker) = &disp.blocker {
            println!("  ⚠ 阻塞门禁: {blocker}");
        } else {
            if let Some(reason) = &disp.status_reason {
                println!("  状态说明: {reason}");
            }
            println!("  执行指令: {}", disp.rendered_instruction);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// flow task：原生蜂群任务旁路命令（建议与观测，不审批、不执行、不改业务工作区）
// ---------------------------------------------------------------------------

fn task_diag(code: &str, scope: impl Into<String>, message: impl Into<String>) -> Diagnostic {
    Diagnostic {
        code: code.to_string(),
        scope: scope.into(),
        message: message.into(),
        suggestion: None,
    }
}

fn completeness_of(diags: &[Diagnostic]) -> Completeness {
    if diags.is_empty() {
        Completeness::Complete
    } else {
        Completeness::Partial
    }
}

fn print_task_envelope<T: Serialize>(
    as_json: bool,
    title: &str,
    envelope: &AdvisoryEnvelope<T>,
) -> Result<()> {
    let body = serde_json::to_string_pretty(envelope)?;
    if as_json {
        println!("{body}");
    } else {
        println!("{title}（完整度：{:?}）", envelope.completeness);
        println!("{body}");
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_flow_compile_command(
    as_json: bool,
    paths: &PreenPaths,
    config: &PreenConfig,
    ledger: &OwnershipLedger,
    action: FlowCommands,
) -> Result<()> {
    let FlowCommands::Compile {
        workflow,
        workflow_file,
        agent,
        level,
        stage,
        previous_hash,
        lang,
        preview,
        apply,
        fallback_full,
        budget,
        tokenizer,
        tokenizer_version,
        token_count,
        full_token_count,
        no_progressive,
        task,
        slug,
        visit,
        task_id,
        attempt,
        model,
        depth,
        brief,
        brief_file,
        contract,
    } = action
    else {
        unreachable!("run_flow_compile_command called with non-Compile action")
    };

    if preview && apply {
        bail!("`--preview` 与 `--apply` 不能同时指定");
    }
    if workflow.is_some() == workflow_file.is_some() {
        bail!("`--workflow` 与 `--workflow-file` 必须且只能指定一个");
    }
    if visit == 0 {
        bail!("--visit 必须 >= 1");
    }
    if attempt == 0 {
        bail!("--attempt 必须 >= 1");
    }
    if brief.is_some() && brief_file.is_some() {
        bail!("`--brief` 与 `--brief-file` 不能同时指定");
    }
    let explicit_level = level
        .as_deref()
        .map(|raw| {
            CompileLevel::from_str_opt(raw).with_context(|| {
                format!("非法 `--level` 值 `{raw}`，仅支持 compact、summary、detail 或 full")
            })
        })
        .transpose()?;
    let single_render = !preview && !apply;
    let compile_level = if single_render && fallback_full {
        CompileLevel::Full
    } else {
        explicit_level.unwrap_or(CompileLevel::Compact)
    };
    let check_stage_level = if single_render {
        Some(compile_level)
    } else {
        explicit_level
    };
    if matches!(
        check_stage_level,
        Some(CompileLevel::Summary | CompileLevel::Detail)
    ) && stage.is_none()
    {
        bail!(
            "`--level {}` 必须同时指定 `--stage`",
            check_stage_level.unwrap().as_str()
        );
    }
    let lang_val = match lang.trim().to_ascii_lowercase().as_str() {
        "zh" | "zh-cn" => crate::i18n::Language::ZhCn,
        "en" | "en-us" => crate::i18n::Language::EnUs,
        other => bail!("非法 `--lang` 值 `{other}`，仅支持 zh 或 en"),
    };
    let depth_val = match depth {
        Some(d) => InstructionDepth::from_str_opt(&d).with_context(|| {
            format!("非法 `--depth` 值 `{d}`，仅支持 brief、guided 或 detailed")
        })?,
        None => InstructionDepth::Detailed,
    };
    let task_brief =
        if let Some(path) = brief_file {
            Some(fs::read_to_string(&path).with_context(|| {
                format!("读取 `--brief-file` UTF-8 文本失败：{}", path.display())
            })?)
        } else {
            brief
        };

    let has_any_tokenizer_field = tokenizer.is_some()
        || tokenizer_version.is_some()
        || token_count.is_some()
        || full_token_count.is_some();
    let tokenizer_measurement = if has_any_tokenizer_field {
        let (Some(name), Some(version), Some(l0_tokens), Some(full_tokens)) =
            (tokenizer, tokenizer_version, token_count, full_token_count)
        else {
            bail!(
                "使用 tokenizer 测量时必须同时提供 `--tokenizer`、`--tokenizer-version`、`--token-count` 与 `--full-token-count`（不提供估算默认值）"
            );
        };
        Some(TokenizerMeasurement {
            name,
            version,
            arg_substitution_note:
                "CLI 显式传入的外部实测 L0 Token 计数（参数替换口径由外部测量方保证）".to_string(),
            count_boundary_note: "CLI 显式传入的外部实测 Token 计数，非 Preen 本地估算".to_string(),
            l0_tokens,
            full_tokens,
        })
    } else {
        None
    };

    let parse_agents = |raw: &str| -> Result<BTreeSet<AgentId>> {
        let mut set = BTreeSet::new();
        for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            set.insert(
                part.parse::<AgentId>()
                    .with_context(|| format!("未知客户端标识 `{part}`"))?,
            );
        }
        Ok(set)
    };

    if apply
        && !fallback_full
        && matches!(
            explicit_level,
            Some(CompileLevel::Summary | CompileLevel::Detail)
        )
    {
        bail!(
            "`--apply` 仅支持持久化入口层级 `compact` 或 `full`；`summary`/`detail` 仅用于运行期按需查询"
        );
    }
    if apply {
        let explicit_agents = match &agent {
            Some(raw) => {
                let set = parse_agents(raw)?;
                if set.is_empty() {
                    bail!("`--agent` 至少包含一个有效客户端");
                }
                Some(set)
            }
            None => None,
        };
        let requested_mode = if fallback_full {
            None
        } else {
            explicit_level.map(CompileLevel::as_str)
        };
        let external_def = if let Some(path) = &workflow_file {
            let raw = fs::read_to_string(path)
                .with_context(|| format!("读取工作流定义文件失败：{}", path.display()))?;
            let def: WorkflowDefinition = serde_json::from_str(&raw)
                .or_else(|_| toml::from_str(&raw))
                .context("解析 `--workflow-file` 失败（需为合法的工作流 JSON 或 TOML）")?;
            def.validate()?;
            Some(def)
        } else {
            None
        };
        let source = match &external_def {
            Some(def) => MountDefinitionSource::External { def },
            None => MountDefinitionSource::ById {
                id: workflow.as_deref().unwrap(),
            },
        };
        let env = apply_and_persist_compiled_mounts_from_source(
            paths,
            source,
            explicit_agents.as_ref(),
            requested_mode,
            fallback_full,
            lang_val,
        )?;
        return print_task_envelope(as_json, "工作流挂载应用结果", &env);
    }

    let def = if let Some(id) = workflow {
        load_workflow_definition(paths, &id, config.workflows.get(&id))
            .with_context(|| format!("未在 `~/.agents/workflows/` 中找到工作流 `{id}`"))?
    } else {
        let path = workflow_file.unwrap();
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("读取工作流定义文件失败：{}", path.display()))?;
        let def: WorkflowDefinition = serde_json::from_str(&raw)
            .or_else(|_| toml::from_str(&raw))
            .context("解析 `--workflow-file` 失败（需为合法的工作流 JSON 或 TOML）")?;
        def.validate()?;
        def
    };

    if preview {
        if !fallback_full
            && matches!(
                explicit_level,
                Some(CompileLevel::Summary | CompileLevel::Detail)
            )
        {
            bail!(
                "`--preview` 仅支持持久化入口层级 `compact` 或 `full`；`summary`/`detail` 仅用于运行期按需查询"
            );
        }
        let target_agents = match &agent {
            Some(raw) => {
                let set = parse_agents(raw)?;
                if set.is_empty() {
                    bail!("`--agent` 至少包含一个有效客户端");
                }
                set
            }
            None => {
                let existing = config.workflows.get(&def.id).map(|e| &e.agents);
                let Some(existing) = existing.filter(|s| !s.is_empty()) else {
                    bail!(
                        "`--preview` 未指定 `--agent`，且配置 `workflows.{}` 中无已启用客户端",
                        def.id
                    );
                };
                existing.clone()
            }
        };
        let requested_mode = if fallback_full {
            None
        } else {
            explicit_level.map(CompileLevel::as_str)
        };
        let mut modes = BTreeMap::new();
        if let Some(reg) = config.workflows.get(&def.id) {
            for (k, v) in &reg.agent_compile_modes {
                if target_agents.contains(k) {
                    modes.insert(*k, v.clone());
                }
            }
        }
        let scoped = WorkflowRegistryEntry {
            agents: target_agents,
            agent_compile_modes: modes,
            ..Default::default()
        };
        let env = preview_compiled_mounts(
            paths,
            &def,
            &scoped,
            &ledger.managed_workflows,
            requested_mode,
            fallback_full,
            lang_val,
        );
        return print_task_envelope(as_json, "工作流挂载预览", &env);
    }

    let target_agents = match &agent {
        Some(raw) => parse_agents(raw)?,
        None => BTreeSet::from([AgentId::ClaudeCode]),
    };
    if target_agents.len() != 1 {
        bail!(
            "单次渲染仅支持一个客户端（当前 {} 个）；多客户端请使用 `--preview` 或 `--apply`",
            target_agents.len()
        );
    }
    let req_agent = *target_agents.iter().next().unwrap();
    let req = CompileRequest {
        agent: req_agent,
        level: compile_level,
        lang: lang_val,
        stage: stage.as_deref(),
        previous_hash: previous_hash.as_deref(),
        supports_progressive_load: !no_progressive,
        task: task.as_deref(),
        slug: slug.as_deref(),
        visit,
        task_id: task_id.as_deref(),
        attempt: Some(attempt),
        model: model.as_deref(),
        depth: depth_val,
        task_brief: task_brief.as_deref(),
        contract_refs: &contract,
        budget_tokens: DEFAULT_L0_TOKEN_BUDGET,
        min_reduction_pct: DEFAULT_L0_MIN_REDUCTION_PCT,
        tokenizer: tokenizer_measurement,
        overhead: None,
    };
    let env = compile_workflow(paths, &def, &req);
    if budget && !as_json {
        let b = &env.data.budget;
        println!(
            "预算摘要：L0 {} 字符 / full {} 字符，token_count={:?} / budget={}，reduction_pct={:?}%",
            b.l0_chars, b.full_chars, b.token_count, b.budget_tokens, b.reduction_pct
        );
    }
    print_task_envelope(as_json, "工作流编译结果", &env)
}

fn resolve_task_artifact_root(
    cwd: &Path,
    slug: Option<&str>,
    artifact_dir: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(dir) = artifact_dir {
        if let Some(s) = slug {
            let nested = dir.join(".preen").join("flow").join(s);
            if nested.join("tasks.json").exists()
                || nested.join("workers").exists()
                || nested.join("join.json").exists()
            {
                return Ok(nested);
            }
        }
        return Ok(dir.to_path_buf());
    }
    if let Some(s) = slug {
        let default_root = cwd.join(".preen").join("flow").join(s);
        if fs::symlink_metadata(&default_root).is_ok() {
            let canon_root = fs::canonicalize(&default_root).map_err(|e| {
                anyhow::anyhow!(
                    "tasks_symlink_escape：无法解析默认任务目录 {}：{e}",
                    default_root.display()
                )
            })?;
            let canon_ws = fs::canonicalize(cwd).context("解析工作区路径失败")?;
            if !canon_root.starts_with(&canon_ws) {
                bail!(
                    "tasks_symlink_escape：默认任务目录为越界符号链接，拒绝访问：{}",
                    default_root.display()
                );
            }
        }
        return Ok(default_root);
    }
    Ok(cwd.to_path_buf())
}

fn parse_kv_usize(raw: &str, flag: &str) -> Result<(String, usize)> {
    let (key, val) = raw
        .split_once('=')
        .with_context(|| format!("{flag} 参数 `{raw}` 格式应为 key=value"))?;
    if key.trim().is_empty() {
        bail!("{flag} 参数 `{raw}` 的 key 不能为空");
    }
    let n = val
        .trim()
        .parse::<usize>()
        .with_context(|| format!("{flag} 参数 `{raw}` 的值必须是非负整数"))?;
    Ok((key.trim().to_string(), n))
}

fn parse_kv_u32(raw: &str, flag: &str) -> Result<(String, u32)> {
    let (key, val) = raw
        .split_once('=')
        .with_context(|| format!("{flag} 参数 `{raw}` 格式应为 key=value"))?;
    if key.trim().is_empty() {
        bail!("{flag} 参数 `{raw}` 的 key 不能为空");
    }
    let n = val
        .trim()
        .parse::<u32>()
        .with_context(|| format!("{flag} 参数 `{raw}` 的值必须是 u32 整数"))?;
    Ok((key.trim().to_string(), n))
}

fn parse_kv_string(raw: &str, flag: &str) -> Result<(String, String)> {
    let (key, val) = raw
        .split_once('=')
        .with_context(|| format!("{flag} 参数 `{raw}` 格式应为 key=value"))?;
    if key.trim().is_empty() || val.trim().is_empty() {
        bail!("{flag} 参数 `{raw}` 的 key 和 value 均不能为空");
    }
    Ok((key.trim().to_string(), val.trim().to_string()))
}

#[allow(clippy::too_many_arguments)]
fn build_concurrency_policy(
    mode: &str,
    slots: Option<usize>,
    max_parallel: Option<usize>,
    model_cap: &[String],
    account_cap: &[String],
    model_account: &[String],
    active: usize,
) -> Result<ConcurrencyPolicy> {
    let mut policy = ConcurrencyPolicy {
        mode: mode.parse::<FlowMode>()?,
        host_slots: slots,
        max_parallel_override: max_parallel,
        observed_active: active,
        ..Default::default()
    };
    for item in model_cap {
        let (k, v) = parse_kv_usize(item, "--model-cap")?;
        policy.model_caps.insert(k, v);
    }
    for item in account_cap {
        let (k, v) = parse_kv_usize(item, "--account-cap")?;
        policy.account_caps.insert(k, v);
    }
    for item in model_account {
        let (k, v) = parse_kv_string(item, "--model-account")?;
        policy.model_accounts.insert(k, v);
    }
    Ok(policy)
}

fn read_stdin_string() -> Result<String> {
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .context("读取标准输入失败")?;
    Ok(buf)
}

/// 解析显式提供的计划文件/标准输入，或 `<artifact_root>/tasks.json`；均无则返回 None。
fn try_load_plan_from_sources(
    artifact_root: &Path,
    file: Option<&Path>,
    stdin: bool,
    ws: &Path,
) -> Result<Option<NormalizedPlan>> {
    let raw = if stdin {
        Some(read_stdin_string()?)
    } else if let Some(p) = file {
        Some(fs::read_to_string(p).with_context(|| format!("读取任务计划失败：{}", p.display()))?)
    } else {
        let default_path = artifact_root.join("tasks.json");
        match fs::symlink_metadata(&default_path) {
            Ok(_) => {
                let canonical_root = fs::canonicalize(artifact_root).map_err(|e| {
                    anyhow::anyhow!(
                        "tasks_symlink_escape：无法解析 artifact_root {}：{e}",
                        artifact_root.display()
                    )
                })?;
                let canonical_target = fs::canonicalize(&default_path).map_err(|e| {
                    anyhow::anyhow!(
                        "tasks_symlink_escape：无法解析默认任务计划 {}：{e}",
                        default_path.display()
                    )
                })?;
                if !canonical_target.starts_with(&canonical_root) {
                    bail!(
                        "tasks_symlink_escape：默认任务计划路径为越界符号链接或指向 artifact_root 之外，拒绝读取：{}",
                        default_path.display()
                    );
                }
                if fs::metadata(&canonical_target)?.is_file() {
                    Some(fs::read_to_string(&canonical_target).with_context(|| {
                        format!("读取任务计划失败：{}", canonical_target.display())
                    })?)
                } else {
                    None
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        }
    };
    match raw {
        Some(text) => {
            let input = parse_task_plan_json(&text)?;
            let mut plan = normalize_plan(&input.tasks, Some(ws));
            plan.plan_rev = input.plan_rev;
            Ok(Some(plan))
        }
        None => Ok(None),
    }
}

fn load_previous_plan(
    ws: &Path,
    run_id: Option<&str>,
    previous: Option<&Path>,
    previous_rev: Option<u64>,
) -> Result<Option<NormalizedPlan>> {
    if let Some(path) = previous {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("读取上一版计划失败：{}", path.display()))?;
        if let Ok(saved) = serde_json::from_str::<NormalizedPlan>(&raw) {
            return Ok(Some(saved));
        }
        let input = parse_task_plan_json(&raw)?;
        let mut plan = normalize_plan(&input.tasks, Some(ws));
        plan.plan_rev = input.plan_rev;
        return Ok(Some(plan));
    }
    if let (Some(rev), Some(rid)) = (previous_rev, run_id) {
        return Ok(Some(load_normalized_plan(ws, rid, Some(rev))?));
    }
    Ok(None)
}

fn make_plan_diff(
    ws: &Path,
    run_id: Option<&str>,
    previous: Option<&Path>,
    previous_rev: Option<u64>,
    current: &NormalizedPlan,
) -> Result<Option<PlanDiff>> {
    Ok(load_previous_plan(ws, run_id, previous, previous_rev)?
        .as_ref()
        .map(|prev| diff_plans(prev, current)))
}

fn load_selected_attempts(items: &[String]) -> Result<BTreeMap<String, u32>> {
    let mut map = BTreeMap::new();
    for item in items {
        let (k, v) = parse_kv_u32(item, "--selected")?;
        map.insert(k, v);
    }
    Ok(map)
}

#[derive(Debug, Serialize)]
struct GraphReport {
    duplicate_ids: Vec<String>,
    missing_dependencies: Vec<(String, String)>,
    self_loops: Vec<String>,
    cycle_members: Vec<String>,
    anomalous_tasks: Vec<String>,
    anomalous_subgraphs: Vec<Vec<String>>,
    topo_levels: BTreeMap<String, usize>,
    downstream_fanout: BTreeMap<String, usize>,
}

impl From<GraphAnalysis> for GraphReport {
    fn from(g: GraphAnalysis) -> Self {
        Self {
            duplicate_ids: g.duplicate_ids,
            missing_dependencies: g.missing_dependencies,
            self_loops: g.self_loops,
            cycle_members: g.cycle_members,
            anomalous_tasks: g.anomalous_tasks,
            anomalous_subgraphs: g.anomalous_subgraphs,
            topo_levels: g.topo_levels,
            downstream_fanout: g.downstream_fanout,
        }
    }
}

#[derive(Debug, Serialize)]
struct TaskPlanReport {
    plan_rev: Option<u64>,
    observed_active: usize,
    plan_digest: String,
    tasks: Vec<NormalizedTask>,
    graph: GraphReport,
    batches: Vec<crate::core::flow_tasks::SuggestedBatch>,
    host_direct_suggestions: Vec<String>,
    needs_recheck: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan_diff: Option<PlanDiff>,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_plan_path: Option<String>,
}

#[derive(Debug, Serialize)]
struct TaskListReport {
    tasks: Vec<TaskView>,
    needs_recheck: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plan_diff: Option<PlanDiff>,
}

#[derive(Debug, Serialize)]
struct ReadyTasksReport {
    ready: Vec<String>,
    insufficient_evidence: Vec<String>,
    blocked_by_predecessor: Vec<String>,
    anomalous: Vec<String>,
    completed: Vec<String>,
    batches: Vec<crate::core::flow_tasks::SuggestedBatch>,
}

#[derive(Debug, Serialize)]
struct JoinReport {
    #[serde(flatten)]
    view: JoinView,
    #[serde(skip_serializing_if = "Option::is_none")]
    record_outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    event_key: Option<String>,
}

#[derive(Debug, Serialize)]
struct RecordEventReport {
    outcome: String,
    run_id: String,
    event_id: String,
    path: String,
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

pub fn run_flow_task_command(as_json: bool, action: FlowTaskCommands) -> Result<()> {
    match action {
        FlowTaskCommands::Plan {
            file,
            stdin,
            slug,
            cwd,
            artifact_dir,
            previous,
            previous_rev,
            run_id,
            plan_rev,
            save,
            mode,
            slots,
            max_parallel,
            model_cap,
            account_cap,
            model_account,
            active,
            completed,
        } => {
            let ws = match cwd {
                Some(p) => p,
                None => env::current_dir().context("无法获取当前工作目录")?,
            };
            let artifact_root =
                resolve_task_artifact_root(&ws, slug.as_deref(), artifact_dir.as_deref())?;
            let mut plan =
                match try_load_plan_from_sources(&artifact_root, file.as_deref(), stdin, &ws)? {
                    Some(p) => p,
                    None => bail!(
                        "未找到任务计划：请通过 --stdin、--file 或在 {} 提供 tasks.json",
                        artifact_root.display()
                    ),
                };
            plan.plan_rev = plan_rev.or(plan.plan_rev);
            let rev = plan.plan_rev.unwrap_or(1);
            let saved_plan_path = if save {
                let rid = run_id.as_deref().context("--save 必须同时提供 --run-id")?;
                let path = save_normalized_plan(&ws, rid, rev, &plan)?;
                Some(path.to_string_lossy().into_owned())
            } else {
                None
            };
            let graph = analyze_task_graph(&plan.tasks);
            let policy = build_concurrency_policy(
                &mode,
                slots,
                max_parallel,
                &model_cap,
                &account_cap,
                &model_account,
                active,
            )?;
            let completed_set: BTreeSet<String> = completed.into_iter().collect();
            let suggestion: BatchSuggestion = suggest_batches(&plan.tasks, &completed_set, &policy);
            let plan_diff = make_plan_diff(
                &ws,
                run_id.as_deref(),
                previous.as_deref(),
                previous_rev,
                &plan,
            )?;
            let needs_recheck = plan_diff
                .as_ref()
                .map(|d| d.needs_recheck.clone())
                .unwrap_or_default();

            let mut diagnostics = Vec::new();
            diagnostics.extend(plan.diagnostics.iter().cloned());
            diagnostics.extend(suggestion.diagnostics.iter().cloned());
            let has_conflict = suggestion.batches.iter().any(|b| !b.conflicts.is_empty());
            let mut completeness = completeness_of(&diagnostics);
            if has_conflict {
                completeness = Completeness::Partial;
            }

            let report = TaskPlanReport {
                plan_rev: plan.plan_rev,
                observed_active: suggestion.observed_active,
                plan_digest: plan.plan_digest.clone(),
                tasks: plan.tasks.clone(),
                graph: graph.into(),
                batches: suggestion.batches,
                host_direct_suggestions: suggestion.host_direct_suggestions,
                needs_recheck,
                plan_diff,
                saved_plan_path,
            };
            print_task_envelope(
                as_json,
                "任务计划建议",
                &AdvisoryEnvelope::new(report, completeness, diagnostics),
            )?;
        }
        FlowTaskCommands::List {
            file,
            stdin,
            slug,
            cwd,
            artifact_dir,
            run_id,
            previous,
            previous_rev,
            max_retries,
        } => {
            let ws = match cwd {
                Some(p) => p,
                None => env::current_dir().context("无法获取当前工作目录")?,
            };
            let artifact_root =
                resolve_task_artifact_root(&ws, slug.as_deref(), artifact_dir.as_deref())?;
            let mut extra_plan_diags: Vec<Diagnostic> = Vec::new();
            let plan =
                match try_load_plan_from_sources(&artifact_root, file.as_deref(), stdin, &ws)? {
                    Some(p) => Some(p),
                    None => match run_id.as_deref() {
                        Some(rid) => {
                            let plans_dir = ws.join(".preen/flow/runs").join(rid).join("plans");
                            let has_saved = match fs::read_dir(&plans_dir) {
                                Ok(entries) => entries.flatten().any(|en| {
                                    en.path()
                                        .extension()
                                        .map(|ext| ext == "json")
                                        .unwrap_or(false)
                                }),
                                Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
                                Err(e) => {
                                    extra_plan_diags.push(Diagnostic {
                                        code: "plan_load_error".into(),
                                        scope: format!("runs/{rid}/plans"),
                                        message: format!("读取已保存任务计划失败：{e}"),
                                        suggestion: Some(
                                            "请检查 plans 目录权限与 JSON 完整性".into(),
                                        ),
                                    });
                                    false
                                }
                            };
                            if !has_saved {
                                None
                            } else {
                                match load_normalized_plan(&ws, rid, None) {
                                    Ok(p) => Some(p),
                                    Err(e) => {
                                        extra_plan_diags.push(Diagnostic {
                                            code: "plan_load_error".into(),
                                            scope: format!("runs/{rid}/plans"),
                                            message: format!("读取已保存任务计划失败：{e}"),
                                            suggestion: Some(
                                                "请检查 plans 目录权限与 JSON 完整性".into(),
                                            ),
                                        });
                                        None
                                    }
                                }
                            }
                        }
                        None => None,
                    },
                };
            let (legacy, legacy_diags) = load_legacy_receipts(&artifact_root);
            let (events, event_diags) = match run_id.as_deref() {
                Some(rid) => load_task_events(&ws, rid),
                None => (Vec::new(), Vec::new()),
            };
            let empty_tasks = Vec::new();
            let tasks_slice = plan
                .as_ref()
                .map(|p| p.tasks.as_slice())
                .unwrap_or(&empty_tasks);
            let digest = plan.as_ref().map(|p| p.plan_digest.as_str()).unwrap_or("");
            let (views, view_diags) = derive_task_views(tasks_slice, &events, &legacy, digest);
            let mut diagnostics = legacy_diags;
            diagnostics.extend(extra_plan_diags);
            diagnostics.extend(event_diags);
            diagnostics.extend(view_diags);
            for tv in &views {
                if tv.attempts.len() as u32 > max_retries.saturating_add(1) {
                    diagnostics.push(Diagnostic {
                        code: "retry_budget_advisory".into(),
                        scope: tv.task_id.clone(),
                        message: format!(
                            "任务 {} 已观测到 {} 次尝试，超过 max_retries={} 的参考预算",
                            tv.task_id,
                            tv.attempts.len(),
                            max_retries
                        ),
                        suggestion: Some(
                            "仅作建议，不阻断执行；请主控评估根因后决定是否接管".into(),
                        ),
                    });
                }
            }
            let plan_diff = match &plan {
                Some(p) => {
                    make_plan_diff(&ws, run_id.as_deref(), previous.as_deref(), previous_rev, p)?
                }
                None => None,
            };
            let needs_recheck = plan_diff
                .as_ref()
                .map(|d| d.needs_recheck.clone())
                .unwrap_or_default();
            let completeness = completeness_of(&diagnostics);
            let report = TaskListReport {
                tasks: views,
                needs_recheck,
                plan_diff,
            };
            print_task_envelope(
                as_json,
                "任务与尝试视图",
                &AdvisoryEnvelope::new(report, completeness, diagnostics),
            )?;
        }
        FlowTaskCommands::Ready {
            file,
            stdin,
            slug,
            cwd,
            artifact_dir,
            run_id,
            selected,
            mode,
            slots,
            max_parallel,
            model_cap,
            account_cap,
            model_account,
            active,
        } => {
            let ws = match cwd {
                Some(p) => p,
                None => env::current_dir().context("无法获取当前工作目录")?,
            };
            let artifact_root =
                resolve_task_artifact_root(&ws, slug.as_deref(), artifact_dir.as_deref())?;
            let plan =
                match try_load_plan_from_sources(&artifact_root, file.as_deref(), stdin, &ws)? {
                    Some(p) => p,
                    None => match run_id.as_deref() {
                        Some(rid) => load_normalized_plan(&ws, rid, None)?,
                        None => bail!("未找到任务计划：请通过 --stdin、--file 或 tasks.json 提供"),
                    },
                };
            let (legacy, mut diagnostics) = load_legacy_receipts(&artifact_root);
            let (events, event_diags) = match run_id.as_deref() {
                Some(rid) => load_task_events(&ws, rid),
                None => (Vec::new(), Vec::new()),
            };
            diagnostics.extend(event_diags);
            let (views, view_diags) =
                derive_task_views(&plan.tasks, &events, &legacy, &plan.plan_digest);
            diagnostics.extend(view_diags);
            let adopted = load_selected_attempts(&selected)?;
            let policy = build_concurrency_policy(
                &mode,
                slots,
                max_parallel,
                &model_cap,
                &account_cap,
                &model_account,
                active,
            )?;
            let rv: ReadyView = compute_ready_tasks(
                &plan.tasks,
                &views,
                &policy,
                if adopted.is_empty() {
                    None
                } else {
                    Some(&adopted)
                },
            );
            diagnostics.extend(rv.diagnostics.iter().cloned());
            let completeness = completeness_of(&diagnostics);
            let report = ReadyTasksReport {
                ready: rv.ready,
                insufficient_evidence: rv.insufficient_evidence,
                blocked_by_predecessor: rv.blocked_by_predecessor,
                anomalous: rv.anomalous,
                completed: rv.completed,
                batches: rv.batches,
            };
            print_task_envelope(
                as_json,
                "只读可派发任务建议",
                &AdvisoryEnvelope::new(report, completeness, diagnostics),
            )?;
        }
        FlowTaskCommands::Join {
            file,
            stdin,
            slug,
            cwd,
            artifact_dir,
            run_id,
            join_file,
            selected,
            test_focus,
            integrated_workspace,
            source_id,
            event_id,
            record,
            previous,
            previous_rev,
        } => {
            let ws = match cwd {
                Some(p) => p,
                None => env::current_dir().context("无法获取当前工作目录")?,
            };
            let artifact_root =
                resolve_task_artifact_root(&ws, slug.as_deref(), artifact_dir.as_deref())?;
            let plan =
                match try_load_plan_from_sources(&artifact_root, file.as_deref(), stdin, &ws)? {
                    Some(p) => p,
                    None => match run_id.as_deref() {
                        Some(rid) => load_normalized_plan(&ws, rid, None)?,
                        None => bail!("未找到任务计划：请通过 --stdin、--file 或 tasks.json 提供"),
                    },
                };
            let mut legacy_join = match join_file.as_deref() {
                Some(path) => {
                    let raw = fs::read_to_string(path)
                        .with_context(|| format!("读取 join 文件失败：{}", path.display()))?;
                    Some(
                        serde_json::from_str::<LegacyJoinFile>(&raw)
                            .with_context(|| format!("解析 join 文件失败：{}", path.display()))?,
                    )
                }
                None => load_legacy_join(&artifact_root),
            };
            let selected_map = load_selected_attempts(&selected)?;
            if !selected_map.is_empty() || test_focus.is_some() {
                let j = legacy_join.get_or_insert_with(|| LegacyJoinFile {
                    sources: BTreeMap::new(),
                    test_focus: String::new(),
                });
                for (k, v) in &selected_map {
                    j.sources.insert(k.clone(), *v);
                }
                if let Some(tf) = &test_focus {
                    j.test_focus = tf.clone();
                }
            }
            let (legacy, mut diagnostics) = load_legacy_receipts(&artifact_root);
            let (events, event_diags) = match run_id.as_deref() {
                Some(rid) => load_task_events(&ws, rid),
                None => (Vec::new(), Vec::new()),
            };
            diagnostics.extend(event_diags);
            let (views, view_diags) =
                derive_task_views(&plan.tasks, &events, &legacy, &plan.plan_digest);
            diagnostics.extend(view_diags);
            let plan_diff = make_plan_diff(
                &ws,
                run_id.as_deref(),
                previous.as_deref(),
                previous_rev,
                &plan,
            )?;
            let view = compute_join_view(
                &plan,
                &views,
                legacy_join.as_ref(),
                &events,
                plan_diff.as_ref(),
            );
            diagnostics.extend(view.diagnostics.iter().cloned());

            let mut record_outcome = None;
            let mut event_key = None;
            if record {
                let rid = run_id
                    .as_deref()
                    .context("--record 必须同时提供 --run-id")?;
                let now = Utc::now().to_rfc3339();
                let eid = event_id.unwrap_or_else(|| {
                    format!(
                        "join-{}",
                        Utc::now().timestamp_nanos_opt().unwrap_or_default()
                    )
                });
                let mut recorded_sources = view.sources.clone();
                for (tid, att) in &view.selected_attempts {
                    recorded_sources.insert(tid.clone(), *att);
                }
                let payload = json!({
                    "sources": recorded_sources,
                    "integrated_workspace": integrated_workspace,
                    "test_focus": legacy_join.as_ref().map(|j| j.test_focus.clone()),
                    "missing": view.missing,
                    "ambiguous": view.ambiguous,
                });
                let event = TaskEvent {
                    schema_version: FLOW_TASKS_SCHEMA_VERSION.to_string(),
                    run_id: rid.to_string(),
                    source_id,
                    event_id: eid,
                    source_seq: None,
                    kind: "join.recorded".to_string(),
                    occurred_at: now.clone(),
                    recorded_at: now,
                    payload,
                };
                match record_task_event(&ws, &event)? {
                    RecordOutcome::Recorded { key, .. } => {
                        record_outcome = Some("recorded".to_string());
                        event_key = Some(key);
                    }
                    RecordOutcome::Deduplicated { key, .. } => {
                        record_outcome = Some("deduplicated".to_string());
                        event_key = Some(key);
                    }
                    RecordOutcome::Conflict { key, reason, .. } => {
                        record_outcome = Some("conflict".to_string());
                        event_key = Some(key);
                        diagnostics.push(task_diag("event_conflict", "join.recorded", reason));
                    }
                }
            }
            let completeness = completeness_of(&diagnostics);
            let report = JoinReport {
                view,
                record_outcome,
                event_key,
            };
            print_task_envelope(
                as_json,
                "任务汇总建议",
                &AdvisoryEnvelope::new(report, completeness, diagnostics),
            )?;
        }
        FlowTaskCommands::Record {
            run_id,
            cwd,
            event,
            file,
            stdin,
        } => {
            let ws = match cwd {
                Some(p) => p,
                None => env::current_dir().context("无法获取当前工作目录")?,
            };
            let raw = if stdin {
                read_stdin_string()?
            } else if let Some(p) = file {
                fs::read_to_string(&p)
                    .with_context(|| format!("读取事件文件失败：{}", p.display()))?
            } else if let Some(text) = event {
                text
            } else {
                bail!("请通过 --stdin、--file 或 --event 提供事件 JSON");
            };
            let value: Value = serde_json::from_str(&raw).context("解析事件 JSON 失败")?;
            let obj = value.as_object().context("事件 JSON 必须是对象")?;
            if let Some(existing_rid) = obj.get("run_id").and_then(Value::as_str)
                && existing_rid != run_id
            {
                bail!("事件 JSON 中的 run_id `{existing_rid}` 与命令行 --run-id `{run_id}` 不一致");
            }
            let get_str = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
            let now = Utc::now().to_rfc3339();
            let task_event = TaskEvent {
                schema_version: get_str("schema_version")
                    .unwrap_or_else(|| FLOW_TASKS_SCHEMA_VERSION.to_string()),
                run_id: run_id.clone(),
                source_id: get_str("source_id").context("事件 JSON 缺少 source_id")?,
                event_id: get_str("event_id").context("事件 JSON 缺少 event_id")?,
                source_seq: obj.get("source_seq").and_then(Value::as_u64),
                kind: get_str("kind").context("事件 JSON 缺少 kind")?,
                occurred_at: get_str("occurred_at").unwrap_or_else(|| now.clone()),
                recorded_at: get_str("recorded_at").unwrap_or(now),
                payload: obj.get("payload").cloned().unwrap_or_else(|| json!({})),
            };
            let eid = task_event.event_id.clone();
            let outcome_res = record_task_event(&ws, &task_event)?;
            let (outcome, completeness, diagnostics, path, key, reason) = match outcome_res {
                RecordOutcome::Recorded { path, key } => (
                    "recorded",
                    Completeness::Complete,
                    Vec::new(),
                    path,
                    key,
                    None,
                ),
                RecordOutcome::Deduplicated { path, key } => (
                    "deduplicated",
                    Completeness::Complete,
                    Vec::new(),
                    path,
                    key,
                    None,
                ),
                RecordOutcome::Conflict { path, key, reason } => {
                    let diags = vec![task_diag("event_conflict", &key, &reason)];
                    (
                        "conflict",
                        Completeness::Partial,
                        diags,
                        path,
                        key,
                        Some(reason),
                    )
                }
            };
            let report = RecordEventReport {
                outcome: outcome.to_string(),
                run_id,
                event_id: eid,
                path: path.to_string_lossy().into_owned(),
                key,
                reason,
            };
            print_task_envelope(
                as_json,
                "事件记录结果",
                &AdvisoryEnvelope::new(report, completeness, diagnostics),
            )?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// flow snapshot：原生验证快照（只读采集、差异比较、旁路证据记录与评估）
// ---------------------------------------------------------------------------

fn snap_cwd(cwd: Option<PathBuf>) -> Result<PathBuf> {
    match cwd {
        Some(p) => Ok(p),
        None => env::current_dir().context("无法获取当前工作目录"),
    }
}

fn parse_snap_roots(raw: &[String], cwd: &Path) -> Result<Vec<(String, PathBuf)>> {
    if raw.is_empty() {
        return Ok(vec![("default".to_string(), cwd.to_path_buf())]);
    }
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let used: &mut BTreeSet<String> = &mut BTreeSet::new();
    for r in raw {
        let p_as_path = Path::new(r.as_str());
        let resolved = if p_as_path.is_absolute() {
            p_as_path.to_path_buf()
        } else {
            cwd.join(p_as_path)
        };
        let name_id = || {
            p_as_path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "default".to_string())
        };
        let (mut id, path) = if resolved.exists() {
            let id = if raw.len() == 1 {
                "default".to_string()
            } else {
                name_id()
            };
            (id, resolved)
        } else if let Some((k, v)) = r.split_once('=') {
            if !k.trim().is_empty() && !v.trim().is_empty() {
                let vp = Path::new(v);
                let v_resolved = if vp.is_absolute() {
                    vp.to_path_buf()
                } else {
                    cwd.join(vp)
                };
                (k.trim().to_string(), v_resolved)
            } else if raw.len() == 1 {
                ("default".to_string(), resolved)
            } else {
                (name_id(), resolved)
            }
        } else if raw.len() == 1 {
            ("default".to_string(), resolved)
        } else {
            (name_id(), resolved)
        };
        if id.is_empty() {
            id = "default".to_string();
        }
        let base = id.clone();
        let mut n = 2;
        while used.contains(&id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        used.insert(id.clone());
        out.push((id, path));
    }
    Ok(out)
}

fn snap_limits(
    max_file_bytes: Option<u64>,
    max_files: Option<usize>,
    max_total_bytes: Option<u64>,
) -> ScanLimits {
    let mut lim = ScanLimits::default();
    if let Some(v) = max_file_bytes {
        lim.max_file_bytes = v;
    }
    if let Some(v) = max_files {
        lim.max_files = v;
    }
    if let Some(v) = max_total_bytes {
        lim.max_total_bytes = v;
    }
    lim
}

fn snap_excludes(extra: &[String]) -> Vec<String> {
    let mut v = vec![".git".to_string(), ".preen".to_string()];
    for e in extra {
        if !v.contains(e) {
            v.push(e.clone());
        }
    }
    v
}

fn load_write_set(
    write_set_files: &[PathBuf],
    tasks_file: Option<&Path>,
) -> Result<Option<Vec<String>>> {
    if write_set_files.is_empty() && tasks_file.is_none() {
        return Ok(None);
    }
    let mut set = BTreeSet::new();
    for p in write_set_files {
        if p.is_file() {
            let raw = fs::read_to_string(p)
                .with_context(|| format!("读取写集文件失败：{}", p.display()))?;
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(&raw) {
                for item in arr {
                    set.insert(item);
                }
            } else {
                for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
                    set.insert(line.to_string());
                }
            }
        } else {
            set.insert(p.to_string_lossy().into_owned());
        }
    }
    if let Some(tf) = tasks_file {
        for item in write_set_from_tasks_file(tf)? {
            set.insert(item);
        }
    }
    Ok(Some(set.into_iter().collect()))
}

fn load_snap_arg(cwd: &Path, run_id: Option<&str>, spec: &str) -> Result<Vec<SnapshotManifest>> {
    let p = Path::new(spec);
    if p.is_file() {
        let raw =
            fs::read_to_string(p).with_context(|| format!("读取快照文件失败：{}", p.display()))?;
        let val: Value = serde_json::from_str(&raw)?;
        if let Some(arr) = val.get("snapshots").and_then(Value::as_array) {
            return Ok(serde_json::from_value(Value::Array(arr.clone()))?);
        }
        if let Some(obj) = val.get("snapshot").filter(|v| v.is_object()) {
            return Ok(vec![serde_json::from_value(obj.clone())?]);
        }
        if let Some(arr) = val.as_array() {
            return Ok(serde_json::from_value(Value::Array(arr.clone()))?);
        }
        return Ok(vec![serde_json::from_value(val)?]);
    }
    Ok(vec![load_snapshot(Some(cwd), run_id, spec)?])
}

fn load_evidences_file(path: &Path) -> Result<Vec<VerificationEvidence>> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取证据文件失败：{}", path.display()))?;
    let val: Value = serde_json::from_str(&raw)?;
    if let Some(arr) = val.as_array() {
        Ok(serde_json::from_value(Value::Array(arr.clone()))?)
    } else {
        Ok(vec![serde_json::from_value(val)?])
    }
}

fn latest_snap_at_point<'a>(
    map: &'a BTreeMap<String, SnapshotManifest>,
    point: CapturePoint,
    root_id: &str,
) -> Option<&'a SnapshotManifest> {
    map.values()
        .filter(|s| s.point == point && s.root_id == root_id)
        .max_by(|a, b| {
            DateTime::parse_from_rfc3339(&a.scan_ended_at)
                .ok()
                .cmp(&DateTime::parse_from_rfc3339(&b.scan_ended_at).ok())
                .then_with(|| a.scan_ended_at.cmp(&b.scan_ended_at))
                .then_with(|| a.snapshot_id.cmp(&b.snapshot_id))
        })
}

fn ctx_json_strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn run_flow_context_command(
    as_json: bool,
    paths: &PreenPaths,
    config: &PreenConfig,
    action: FlowCommands,
) -> Result<()> {
    let FlowCommands::Context {
        workflow,
        workflow_file,
        stage,
        audience,
        task,
        slug,
        visit,
        task_id,
        attempt,
        model,
        depth,
        brief,
        brief_file,
        retry_reason,
        previous_brief_ref,
        contract,
        input_json,
        stdin,
        max_input_tokens,
        reserve_tokens,
        planning_unknown,
        export,
        cwd,
        artifact_dir,
    } = action
    else {
        unreachable!("run_flow_context_command called with non-Context action")
    };

    if visit == 0 {
        bail!("--visit 必须 >= 1");
    }
    if attempt == 0 {
        bail!("--attempt 必须 >= 1");
    }

    if workflow.is_some() == workflow_file.is_some() {
        bail!("`--workflow` 与 `--workflow-file` 必须且只能指定一个");
    }
    let def = if let Some(id) = workflow {
        let root = match &cwd {
            Some(path) => path.clone(),
            None => env::current_dir()?,
        };
        let run = if let Some(slug) = slug.as_deref() {
            validate_safe_slug(slug)?;
            if root
                .join(".preen/flow")
                .join(slug)
                .join("state.json")
                .try_exists()?
            {
                Some(load_flow_run_state(&root, slug)?)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(state) = run {
            if state.workflow_id != id {
                bail!("实例工作流与 --workflow 不匹配");
            }
            load_run_definition(paths, &state)?
        } else {
            load_workflow_definition(paths, &id, config.workflows.get(&id))
                .with_context(|| format!("未在 `~/.agents/workflows/` 中找到工作流 `{id}`"))?
        }
    } else {
        let path = workflow_file.unwrap();
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("读取工作流定义文件失败：{}", path.display()))?;
        let def: WorkflowDefinition = serde_json::from_str(&raw)
            .or_else(|_| toml::from_str(&raw))
            .context("解析 `--workflow-file` 失败（需为合法的工作流 JSON 或 TOML）")?;
        def.validate()?;
        def
    };

    let aud = match audience.trim().to_ascii_lowercase().as_str() {
        "host" => ContextAudience::Host,
        "worker" => ContextAudience::Worker,
        other => bail!("非法 `--audience` 值 `{other}`，仅支持 host 或 worker"),
    };
    if export && aud != ContextAudience::Worker {
        bail!("`--export` 仅支持 `--audience worker`");
    }
    let depth_val = match depth {
        Some(d) => InstructionDepth::from_str_opt(&d).with_context(|| {
            format!("非法 `--depth` 值 `{d}`，仅支持 brief、guided 或 detailed")
        })?,
        None => InstructionDepth::Detailed,
    };
    if brief.is_some() && brief_file.is_some() {
        bail!("`--brief` 与 `--brief-file` 不能同时指定");
    }
    let cli_brief =
        if let Some(path) = brief_file {
            Some(fs::read_to_string(&path).with_context(|| {
                format!("读取 `--brief-file` UTF-8 文本失败：{}", path.display())
            })?)
        } else {
            brief
        };

    let input_val: Option<Value> = if input_json.is_some() && stdin {
        bail!("`--input-json` 与 `--stdin` 不能同时指定");
    } else if let Some(path) = input_json {
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("读取 `--input-json` 失败：{}", path.display()))?;
        Some(serde_json::from_str(&raw).context("解析 `--input-json` JSON 失败")?)
    } else if stdin {
        let mut raw = String::new();
        io::stdin()
            .read_to_string(&mut raw)
            .context("从标准输入读取 JSON 失败")?;
        Some(serde_json::from_str(&raw).context("解析 `--stdin` JSON 失败")?)
    } else {
        None
    };

    let empty_val = Value::Null;
    let iv = input_val.as_ref().unwrap_or(&empty_val);
    if input_val.is_some()
        && let Some(key) = find_sensitive_key(iv)
    {
        bail!("输入 JSON 包含敏感字段 `{key}`，拒绝处理");
    }
    let json_brief = iv
        .get("task_brief")
        .and_then(Value::as_str)
        .map(str::to_string);
    let json_contracts = ctx_json_strings(iv.get("contract_refs"));
    let mut input_snippets = BTreeMap::new();
    if let Some(map) = iv.get("input_snippets").and_then(Value::as_object) {
        for (k, v) in map {
            if let Some(s) = v.as_str() {
                input_snippets.insert(k.clone(), s.to_string());
            }
        }
    }
    let allowed_write = ctx_json_strings(iv.get("allowed_write"));
    let allowed_create = ctx_json_strings(iv.get("allowed_create"));
    let forbidden_write = ctx_json_strings(iv.get("forbidden_write"));
    let acceptance_criteria = ctx_json_strings(iv.get("acceptance_criteria"));
    let eff_retry = retry_reason.or_else(|| {
        iv.get("retry_reason")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let eff_prev_ref = previous_brief_ref.or_else(|| {
        iv.get("previous_brief_ref")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let eff_max_tokens = max_input_tokens.or_else(|| {
        iv.get("max_input_tokens")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
    });
    let eff_reserve_tokens = reserve_tokens.or_else(|| {
        iv.get("reserve_tokens")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
    });
    let eff_planning_unknown = planning_unknown
        || iv
            .get("planning_unknown")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let task_brief = cli_brief.or(json_brief);
    let contract_refs = if !contract.is_empty() {
        contract
    } else {
        json_contracts
    };

    if aud == ContextAudience::Host {
        let envelope = build_host_context(
            &def,
            &stage,
            &HostContextRequest {
                task: task.as_deref(),
                slug: slug.as_deref(),
                visit,
            },
        )?;
        if as_json {
            println!("{}", serde_json::to_string_pretty(&envelope)?);
        } else {
            println!("{}", envelope.data.rendered_markdown);
        }
        return Ok(());
    }

    let envelope = build_worker_context(
        &def,
        &stage,
        &WorkerContextRequest {
            task: task.as_deref(),
            slug: slug.as_deref(),
            visit,
            task_id: task_id.as_deref(),
            attempt: Some(attempt),
            model: model.as_deref(),
            depth: depth_val,
            task_brief: task_brief.as_deref(),
            contract_refs: &contract_refs,
            input_snippets: &input_snippets,
            allowed_write: &allowed_write,
            allowed_create: &allowed_create,
            forbidden_write: &forbidden_write,
            acceptance_criteria: &acceptance_criteria,
            retry_reason: eff_retry.as_deref(),
            previous_brief_ref: eff_prev_ref.as_deref(),
            max_input_tokens: eff_max_tokens,
            reserve_tokens: eff_reserve_tokens,
            planning_unknown: eff_planning_unknown,
        },
    )?;

    let export_json = if export {
        let tid = task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .context("`--export` 时必须通过 `--task-id` 指定非空任务 ID")?;
        let root = match artifact_dir.or(cwd) {
            Some(p) => p,
            None => env::current_dir().context("无法获取当前工作目录")?,
        };
        let exp = export_worker_prompt(&root, tid, attempt, &envelope.data)?;
        Some(json!({
            "status": exp.status,
            "path": exp.path,
            "meta_path": exp.meta_path,
            "content_hash": exp.content_hash,
            "previous_hash": exp.previous_hash,
            "cache_key": exp.cache_key,
            "alternate_path": exp.alternate_path,
            "diff": exp.diff,
        }))
    } else {
        None
    };

    if as_json {
        let mut data = serde_json::to_value(&envelope.data)?;
        if let Some(ex) = export_json {
            data["export"] = ex;
        }
        let out = AdvisoryEnvelope {
            schema_version: envelope.schema_version,
            data,
            completeness: envelope.completeness,
            diagnostics: envelope.diagnostics,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("{}", envelope.data.rendered_markdown);
        if let Some(ex) = export_json {
            println!(
                "导出状态: {} ({})",
                ex["status"].as_str().unwrap_or(""),
                ex["path"].as_str().unwrap_or("")
            );
            if let Some(diff) = ex["diff"].as_str() {
                println!("{diff}");
            }
        }
    }
    Ok(())
}

pub fn run_flow_snapshot_command(as_json: bool, action: FlowSnapshotCommands) -> Result<()> {
    match action {
        FlowSnapshotCommands::Capture {
            point,
            root,
            cwd,
            run_id,
            snapshot_id,
            workspace_id,
            scope_version,
            include,
            exclude,
            max_file_bytes,
            max_files,
            max_total_bytes,
            manifest_ref,
            write_set,
            tasks_file,
            baseline,
            save,
            record_event,
            source_id,
            event_id,
        } => {
            if (save || record_event) && run_id.is_none() {
                bail!("--save 或 --record-event 时必须提供 --run-id");
            }
            let cwd = snap_cwd(cwd)?;
            let point: CapturePoint = point.parse()?;
            let roots = parse_snap_roots(&root, &cwd)?;
            let multi = roots.len() > 1;
            let ws = load_write_set(&write_set, tasks_file.as_deref())?;
            let base_snap = match &baseline {
                Some(b) => Some(load_snapshot(Some(&cwd), run_id.as_deref(), b)?),
                None => None,
            };

            let mut manifests = Vec::new();
            let mut saved_paths = Vec::new();
            let mut event_outcomes = Vec::new();
            let mut integrated_diffs = Vec::new();
            let mut diags = Vec::new();
            let mut any_partial = false;

            for (rid, rpath) in &roots {
                let sid = if multi {
                    snapshot_id
                        .as_ref()
                        .map(|p| format!("{p}-{rid}"))
                        .or_else(|| Some(format!("{rid}-{}", point.as_str())))
                } else {
                    snapshot_id.clone()
                };
                let opts = CaptureOptions {
                    point,
                    root_id: rid.clone(),
                    workspace_id: workspace_id.clone(),
                    snapshot_id: sid,
                    scope_version: scope_version.clone(),
                    include_rules: include.clone(),
                    exclude_rules: snap_excludes(&exclude),
                    limits: snap_limits(max_file_bytes, max_files, max_total_bytes),
                    manifest_ref: manifest_ref.clone(),
                };
                let (manifest, comp, mut cdiags) = capture_snapshot(rpath, &opts)?;
                if comp != Completeness::Complete {
                    any_partial = true;
                }
                diags.append(&mut cdiags);

                if save && let Some(r) = run_id.as_deref() {
                    let p = save_snapshot(&cwd, r, &manifest)?;
                    saved_paths.push(p.to_string_lossy().into_owned());
                }
                if record_event && let Some(r) = run_id.as_deref() {
                    let eid = if multi {
                        event_id
                            .as_ref()
                            .map(|e| format!("{e}-{rid}"))
                            .unwrap_or_else(|| format!("snap-captured-{}", manifest.snapshot_id))
                    } else {
                        event_id
                            .clone()
                            .unwrap_or_else(|| format!("snap-captured-{}", manifest.snapshot_id))
                    };
                    let now = Utc::now().to_rfc3339();
                    let ev = SnapshotEvent {
                        schema_version: FLOW_TASKS_SCHEMA_VERSION.to_string(),
                        run_id: r.to_string(),
                        source_id: source_id.clone(),
                        event_id: eid.clone(),
                        source_seq: None,
                        kind: "snapshot.captured".to_string(),
                        occurred_at: now.clone(),
                        recorded_at: now,
                        payload: json!({
                            "snapshot_id": manifest.snapshot_id,
                            "root_id": manifest.root_id,
                            "point": point.as_str(),
                            "manifest_digest": manifest.manifest_digest,
                        }),
                    };
                    match record_snapshot_event(&cwd, &ev)? {
                        SnapshotRecordOutcome::Recorded { path, key } => {
                            event_outcomes.push(json!({
                                "outcome": "recorded", "event_id": eid,
                                "path": path.to_string_lossy(), "key": key, "reason": Value::Null
                            }));
                        }
                        SnapshotRecordOutcome::Deduplicated { path, key } => {
                            event_outcomes.push(json!({
                                "outcome": "deduplicated", "event_id": eid,
                                "path": path.to_string_lossy(), "key": key, "reason": Value::Null
                            }));
                        }
                        SnapshotRecordOutcome::Conflict { path, key, reason } => {
                            any_partial = true;
                            diags.push(task_diag("event_conflict", &key, &reason));
                            event_outcomes.push(json!({
                                "outcome": "conflict", "event_id": eid,
                                "path": path.to_string_lossy(), "key": key, "reason": reason
                            }));
                        }
                    }
                }
                if point == CapturePoint::Integrated
                    && let Some(b) = base_snap.as_ref()
                {
                    let (d, dcomp, mut ddiags) =
                        diff_snapshots(b, &manifest, Some(b), ws.as_deref(), &[]);
                    if dcomp != Completeness::Complete {
                        any_partial = true;
                    }
                    diags.append(&mut ddiags);
                    integrated_diffs.push(d);
                }
                manifests.push(manifest);
            }

            let completeness = if any_partial {
                Completeness::Partial
            } else {
                completeness_of(&diags)
            };
            let data = json!({
                "snapshot": if !multi { manifests.first() } else { None },
                "snapshots": manifests,
                "saved_paths": saved_paths,
                "event_outcomes": event_outcomes,
                "integrated_diffs": integrated_diffs,
            });
            print_task_envelope(
                as_json,
                "快照采集结果",
                &AdvisoryEnvelope::new(data, completeness, diags),
            )?;
        }
        FlowSnapshotCommands::Diff {
            from,
            to,
            baseline,
            run_id,
            cwd,
            write_set,
            tasks_file,
            evidence,
        } => {
            let cwd = snap_cwd(cwd)?;
            let mut from_snaps = Vec::new();
            for spec in &from {
                from_snaps.extend(load_snap_arg(&cwd, run_id.as_deref(), spec)?);
            }
            let mut to_snaps = Vec::new();
            for spec in &to {
                to_snaps.extend(load_snap_arg(&cwd, run_id.as_deref(), spec)?);
            }
            let base_snaps = match &baseline {
                Some(b) => load_snap_arg(&cwd, run_id.as_deref(), b)?,
                None => Vec::new(),
            };
            let ws = load_write_set(&write_set, tasks_file.as_deref())?;
            let mut diags = Vec::new();
            let evidences = if let Some(ef) = &evidence {
                load_evidences_file(ef)?
            } else if let Some(r) = run_id.as_deref() {
                let (events, mut ediags) = load_snapshot_events(&cwd, r);
                let (evs, mut cdiags) = collect_evidences_from_events(&events);
                diags.append(&mut ediags);
                diags.append(&mut cdiags);
                evs
            } else {
                Vec::new()
            };

            let mut diffs = Vec::new();
            let mut any_partial = false;
            let mut paired_to: BTreeSet<usize> = BTreeSet::new();
            for f in &from_snaps {
                let match_idx = to_snaps
                    .iter()
                    .enumerate()
                    .find(|(i, t)| !paired_to.contains(i) && t.root_id == f.root_id)
                    .map(|(i, _)| i);
                let Some(ti) = match_idx else {
                    any_partial = true;
                    diags.push(task_diag(
                        "unpaired_root",
                        &f.root_id,
                        format!("from 根 {} 没有配对的 to 根", f.root_id),
                    ));
                    continue;
                };
                paired_to.insert(ti);
                let t = &to_snaps[ti];
                let b = base_snaps.iter().find(|b| b.root_id == f.root_id);
                if baseline.is_some() && b.is_none() {
                    any_partial = true;
                    diags.push(task_diag(
                        "missing_baseline_root",
                        &f.root_id,
                        format!(
                            "显式传入了 --baseline，但根 {} 缺少对应基线，无法计算完整净变化",
                            f.root_id
                        ),
                    ));
                }
                let (d, dcomp, mut ddiags) = diff_snapshots(f, t, b, ws.as_deref(), &evidences);
                if dcomp != Completeness::Complete {
                    any_partial = true;
                }
                diags.append(&mut ddiags);
                diffs.push(d);
            }
            for (i, t) in to_snaps.iter().enumerate() {
                if !paired_to.contains(&i) {
                    any_partial = true;
                    diags.push(task_diag(
                        "unpaired_root",
                        &t.root_id,
                        format!("to 根 {} 没有配对的 from 根", t.root_id),
                    ));
                }
            }
            for b in &base_snaps {
                if !diffs.iter().any(|d| d.root_id == b.root_id) {
                    any_partial = true;
                    diags.push(task_diag(
                        "unpaired_root",
                        &b.root_id,
                        format!("baseline 根 {} 没有配对比较", b.root_id),
                    ));
                }
            }
            let completeness = if any_partial {
                Completeness::Partial
            } else {
                Completeness::Complete
            };
            let data = json!({
                "diff": if diffs.len() == 1 { diffs.first() } else { None },
                "diffs": diffs,
            });
            print_task_envelope(
                as_json,
                "快照差异比较",
                &AdvisoryEnvelope::new(data, completeness, diags),
            )?;
        }
        FlowSnapshotCommands::Record {
            run_id,
            cwd,
            event,
            file,
            stdin,
        } => {
            let count = event.is_some() as u8 + file.is_some() as u8 + stdin as u8;
            if count != 1 {
                bail!("--event、--file、--stdin 必须且只能三选一");
            }
            let raw = if let Some(e) = event {
                e
            } else if let Some(f) = file {
                fs::read_to_string(&f)
                    .with_context(|| format!("读取事件文件失败：{}", f.display()))?
            } else {
                read_stdin_string()?
            };
            let val: Value = serde_json::from_str(&raw)?;
            if let Some(k) = crate::core::flow_snapshot::find_sensitive_key(&val) {
                bail!("事件 JSON 包含禁止的敏感/冗余字段：`{k}`");
            }
            let obj = val.as_object().context("事件 JSON 必须是对象")?;
            if let Some(r) = obj.get("run_id").and_then(Value::as_str)
                && r != run_id
            {
                bail!("事件 JSON 中 run_id（{r}）与 --run-id（{run_id}）不一致");
            }
            let now = Utc::now().to_rfc3339();
            let get_str = |k: &str| obj.get(k).and_then(Value::as_str).map(str::to_string);
            let snap_event = SnapshotEvent {
                schema_version: get_str("schema_version")
                    .unwrap_or_else(|| FLOW_TASKS_SCHEMA_VERSION.to_string()),
                run_id: run_id.clone(),
                source_id: get_str("source_id").unwrap_or_else(|| "preen-cli".to_string()),
                event_id: get_str("event_id").unwrap_or_else(|| {
                    format!("ev-{}", Utc::now().timestamp_nanos_opt().unwrap_or(0))
                }),
                source_seq: obj.get("source_seq").and_then(Value::as_u64),
                kind: get_str("kind").context("事件 JSON 缺少 kind")?,
                occurred_at: get_str("occurred_at").unwrap_or_else(|| now.clone()),
                recorded_at: get_str("recorded_at").unwrap_or(now),
                payload: obj.get("payload").cloned().unwrap_or_else(|| json!({})),
            };
            let eid = snap_event.event_id.clone();
            let outcome_res = record_snapshot_event(&snap_cwd(cwd)?, &snap_event)?;
            let (outcome, completeness, diagnostics, path, key, reason) = match outcome_res {
                SnapshotRecordOutcome::Recorded { path, key } => (
                    "recorded",
                    Completeness::Complete,
                    Vec::new(),
                    path,
                    key,
                    None,
                ),
                SnapshotRecordOutcome::Deduplicated { path, key } => (
                    "deduplicated",
                    Completeness::Complete,
                    Vec::new(),
                    path,
                    key,
                    None,
                ),
                SnapshotRecordOutcome::Conflict { path, key, reason } => {
                    let diags = vec![task_diag("event_conflict", &key, &reason)];
                    (
                        "conflict",
                        Completeness::Partial,
                        diags,
                        path,
                        key,
                        Some(reason),
                    )
                }
            };
            let data = json!({
                "outcome": outcome,
                "run_id": run_id,
                "event_id": eid,
                "path": path.to_string_lossy(),
                "key": key,
                "reason": reason,
            });
            print_task_envelope(
                as_json,
                "快照事件记录结果",
                &AdvisoryEnvelope::new(data, completeness, diagnostics),
            )?;
        }
        FlowSnapshotCommands::Status {
            run_id,
            cwd,
            baseline,
            before,
            after,
            r#final,
            evidence,
            contract_digest,
            root_id,
            workspace_id,
            artifact_dir,
            live,
            root,
            include,
            exclude,
            max_file_bytes,
            max_files,
            max_total_bytes,
        } => {
            let cwd = snap_cwd(cwd)?;
            let mut snapshots = BTreeMap::new();
            let mut evidences = Vec::new();
            let mut extra_diags = Vec::new();

            if let Some(r) = run_id.as_deref() {
                let (map, mut diags) = load_all_run_snapshots(&cwd, r);
                for (k, v) in map {
                    snapshots.insert(k, v);
                }
                extra_diags.append(&mut diags);
                let (events, mut ediags) = load_snapshot_events(&cwd, r);
                let (evs, mut cdiags) = collect_evidences_from_events(&events);
                evidences.extend(evs);
                extra_diags.append(&mut ediags);
                extra_diags.append(&mut cdiags);
            }

            if let Some(ef) = &evidence {
                evidences.extend(load_evidences_file(ef)?);
            }

            let mut explicit_baselines: BTreeMap<String, SnapshotManifest> = BTreeMap::new();
            if let Some(b) = &baseline {
                for m in load_snap_arg(&cwd, run_id.as_deref(), b)? {
                    snapshots.insert(m.snapshot_id.clone(), m.clone());
                    explicit_baselines.entry(m.root_id.clone()).or_insert(m);
                }
            }
            let mut explicit_finals: BTreeMap<String, SnapshotManifest> = BTreeMap::new();
            if let Some(f) = &r#final {
                for m in load_snap_arg(&cwd, run_id.as_deref(), f)? {
                    snapshots.insert(m.snapshot_id.clone(), m.clone());
                    explicit_finals.entry(m.root_id.clone()).or_insert(m);
                }
            }
            let mut explicit_befores: BTreeMap<String, SnapshotManifest> = BTreeMap::new();
            if let Some(b) = &before {
                for m in load_snap_arg(&cwd, run_id.as_deref(), b)? {
                    snapshots.insert(m.snapshot_id.clone(), m.clone());
                    explicit_befores.entry(m.root_id.clone()).or_insert(m);
                }
            }
            let mut explicit_afters: BTreeMap<String, SnapshotManifest> = BTreeMap::new();
            if let Some(a) = &after {
                for m in load_snap_arg(&cwd, run_id.as_deref(), a)? {
                    snapshots.insert(m.snapshot_id.clone(), m.clone());
                    explicit_afters.entry(m.root_id.clone()).or_insert(m);
                }
            }

            let live_rechecked = live;
            let mut live_finals: BTreeMap<String, SnapshotManifest> = BTreeMap::new();
            if live {
                let roots = parse_snap_roots(&root, &cwd)?;
                let shared_ev_root = evidences
                    .first()
                    .map(|e| e.root_id.as_str())
                    .filter(|r| evidences.iter().all(|e| e.root_id == *r));
                let unnamed_single = root.is_empty()
                    || (root.len() == 1 && roots.first().map(|r| r.0.as_str()) == Some("default"));
                for (rid, rpath) in &roots {
                    let eff_root_id = if let Some(explicit_rid) = &root_id {
                        explicit_rid.clone()
                    } else if unnamed_single {
                        shared_ev_root
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| rid.clone())
                    } else {
                        rid.clone()
                    };
                    let root_evs: Vec<&VerificationEvidence> = evidences
                        .iter()
                        .filter(|e| e.root_id == eff_root_id || e.root_id.as_str() == rid.as_str())
                        .collect();
                    let eff_ws = if let Some(explicit_ws) = &workspace_id {
                        Some(explicit_ws.clone())
                    } else {
                        root_evs
                            .first()
                            .and_then(|e| e.workspace_id.clone())
                            .filter(|ws| {
                                root_evs
                                    .iter()
                                    .all(|e| e.workspace_id.as_deref() == Some(ws.as_str()))
                            })
                    };
                    let eff_scope = root_evs
                        .first()
                        .map(|e| e.scope_version.as_str())
                        .filter(|sv| {
                            !sv.is_empty() && root_evs.iter().all(|e| e.scope_version == *sv)
                        })
                        .unwrap_or("v1")
                        .to_string();
                    let opts = CaptureOptions {
                        point: CapturePoint::Final,
                        root_id: eff_root_id,
                        workspace_id: eff_ws,
                        snapshot_id: Some("live-recheck".into()),
                        scope_version: eff_scope,
                        include_rules: include.clone(),
                        exclude_rules: snap_excludes(&exclude),
                        limits: snap_limits(max_file_bytes, max_files, max_total_bytes),
                        manifest_ref: None,
                    };
                    let (m, lcomp, mut cdiags) = capture_snapshot(rpath, &opts)?;
                    if lcomp != Completeness::Complete || !cdiags.is_empty() {
                        extra_diags.append(&mut cdiags);
                    }
                    live_finals.insert(m.root_id.clone(), m);
                }
            }

            let pick_explicit = |map: &BTreeMap<String, SnapshotManifest>,
                                 rid: &str|
             -> Option<SnapshotManifest> { map.get(rid).cloned() };

            let mut group_order: Vec<String> = Vec::new();
            let mut groups: BTreeMap<String, Vec<VerificationEvidence>> = BTreeMap::new();
            for ev in &evidences {
                if !groups.contains_key(&ev.root_id) {
                    group_order.push(ev.root_id.clone());
                }
                groups
                    .entry(ev.root_id.clone())
                    .or_default()
                    .push(ev.clone());
            }

            let mut verifications: Vec<VerificationStatus> = Vec::new();
            let mut comp = Completeness::Complete;
            let mut eval_diags: Vec<Diagnostic> = Vec::new();
            for (idx, rid) in group_order.iter().enumerate() {
                let mut bound_evs = groups[rid].clone();
                for ev in &mut bound_evs {
                    if ev.before_snapshot_id.is_none() {
                        if let Some(bm) = explicit_befores.get(rid) {
                            ev.before_snapshot_id = Some(bm.snapshot_id.clone());
                        } else if before.is_some() {
                            extra_diags.push(task_diag(
                                "missing_before_root",
                                rid,
                                format!("显式传入了 --before，但根 {rid} 缺少对应快照"),
                            ));
                        }
                    }
                    if ev.after_snapshot_id.is_none() {
                        if let Some(am) = explicit_afters.get(rid) {
                            ev.after_snapshot_id = Some(am.snapshot_id.clone());
                        } else if after.is_some() {
                            extra_diags.push(task_diag(
                                "missing_after_root",
                                rid,
                                format!("显式传入了 --after，但根 {rid} 缺少对应快照"),
                            ));
                        }
                    }
                }
                let b = pick_explicit(&explicit_baselines, rid).or_else(|| {
                    latest_snap_at_point(&snapshots, CapturePoint::Baseline, rid).cloned()
                });
                let f = if live {
                    live_finals.get(rid).cloned()
                } else {
                    pick_explicit(&explicit_finals, rid).or_else(|| {
                        latest_snap_at_point(&snapshots, CapturePoint::Final, rid).cloned()
                    })
                };
                let (mut gv, gcomp, mut gdiags) = evaluate_verifications(
                    &bound_evs,
                    &snapshots,
                    b.as_ref(),
                    f.as_ref(),
                    contract_digest.as_deref(),
                    root_id.as_deref(),
                    workspace_id.as_deref(),
                );
                if idx > 0 && gcomp != comp {
                    comp = Completeness::Partial;
                } else if idx == 0 {
                    comp = gcomp;
                }
                verifications.append(&mut gv);
                eval_diags.append(&mut gdiags);
            }
            // 按原 evidence 顺序恢复输出顺序
            let mut ordered = Vec::with_capacity(verifications.len());
            for ev in &evidences {
                if let Some(pos) = verifications
                    .iter()
                    .position(|v| v.verification_id == ev.verification_id)
                {
                    ordered.push(verifications.remove(pos));
                }
            }
            ordered.extend(verifications);
            let mut verifications = ordered;

            let mut legacy_count = 0usize;
            if let Some(ad) = &artifact_dir
                && let Some(legacy) = load_legacy_stamp_status(ad)
            {
                extra_diags.extend(legacy.diagnostics.clone());
                verifications.push(legacy);
                legacy_count += 1;
                if comp == Completeness::Complete {
                    comp = Completeness::Partial;
                }
            }

            if verifications.is_empty() {
                comp = Completeness::Unavailable;
                extra_diags.push(task_diag(
                    "no_evidence",
                    run_id.as_deref().unwrap_or("status"),
                    "无验证证据或旧 stamp 观测，不推导验证成功",
                ));
            }
            if comp == Completeness::Complete && !extra_diags.is_empty() {
                comp = Completeness::Partial;
            }

            let summary = json!({
                "total": verifications.len(),
                "passed": verifications.iter().filter(|v: &&VerificationStatus| v.outcome == VerifyOutcome::Passed).count(),
                "failed": verifications.iter().filter(|v| v.outcome == VerifyOutcome::Failed).count(),
                "unknown_outcome": verifications.iter().filter(|v| v.outcome == VerifyOutcome::Unknown).count(),
                "not_run": verifications.iter().filter(|v| v.outcome == VerifyOutcome::NotRun).count(),
                "current": verifications.iter().filter(|v| v.freshness == VerifyFreshness::Current).count(),
                "stale": verifications.iter().filter(|v| v.freshness == VerifyFreshness::Stale).count(),
                "unknown_freshness": verifications.iter().filter(|v| v.freshness == VerifyFreshness::Unknown).count(),
                "legacy_count": legacy_count,
            });
            let data = json!({
                "verifications": verifications,
                "summary": summary,
                "live_rechecked": live_rechecked,
                "baseline_present": !explicit_baselines.is_empty() || snapshots.values().any(|s| s.point == CapturePoint::Baseline),
                "final_present": !live_finals.is_empty() || !explicit_finals.is_empty() || snapshots.values().any(|s| s.point == CapturePoint::Final),
            });
            let mut top_diags = eval_diags;
            top_diags.append(&mut extra_diags);
            print_task_envelope(
                as_json,
                "验证快照状态",
                &AdvisoryEnvelope::new(data, comp, top_diags),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct TestRouteCli {
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: RouteCommands,
    }

    #[test]
    fn route_agent_args_cli_parses_kebab_case_subcommands() {
        let cli = TestRouteCli::try_parse_from([
            "preen",
            "set-agent-args",
            "--agent",
            "kimi-cli",
            "--args-json",
            r#"["--auto"]"#,
            "--json",
        ])
        .unwrap();
        assert!(cli.json);
        assert!(matches!(
            cli.action,
            RouteCommands::SetAgentArgs { ref agent, ref args_json }
                if agent == "kimi-cli" && args_json == r#"["--auto"]"#
        ));

        let get_cli =
            TestRouteCli::try_parse_from(["preen", "get-agent-args", "--agent", "kimi-cli"])
                .unwrap();
        assert!(!get_cli.json);
        assert!(matches!(
            get_cli.action,
            RouteCommands::GetAgentArgs { ref agent } if agent == "kimi-cli"
        ));
    }

    #[test]
    fn route_agent_args_run_persists_reads_and_clears_without_saving_invalid_input() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let mut config = PreenConfig::default();

        run_route_command(
            true,
            &paths,
            &mut config,
            RouteCommands::GetAgentArgs {
                agent: "kimi-cli".into(),
            },
        )
        .unwrap();
        assert!(!paths.preen_toml_path().exists());

        run_route_command(
            true,
            &paths,
            &mut config,
            RouteCommands::SetAgentArgs {
                agent: "kimi-cli".into(),
                args_json: r#"["--auto","a b"]"#.into(),
            },
        )
        .unwrap();
        let reloaded = PreenConfig::load_or_default(&paths).unwrap();
        assert_eq!(
            reloaded.routing.agent_args.get(&ManagedAgentId::KimiCli),
            Some(&vec!["--auto".to_string(), "a b".to_string()])
        );

        let disk_before = fs::read_to_string(paths.preen_toml_path()).unwrap();
        run_route_command(
            true,
            &paths,
            &mut config,
            RouteCommands::GetAgentArgs {
                agent: "kimi-cli".into(),
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(paths.preen_toml_path()).unwrap(),
            disk_before
        );

        for bad in [
            r#"["ok",1]"#,
            r#""--auto""#,
            "null",
            "not-json",
            r#"["bad\u0000arg"]"#,
        ] {
            let res = run_route_command(
                true,
                &paths,
                &mut config,
                RouteCommands::SetAgentArgs {
                    agent: "kimi-cli".into(),
                    args_json: bad.to_string(),
                },
            );
            assert!(res.is_err(), "expected failure for {bad}");
            assert_eq!(
                fs::read_to_string(paths.preen_toml_path()).unwrap(),
                disk_before
            );
            assert_eq!(
                config.routing.agent_args.get(&ManagedAgentId::KimiCli),
                Some(&vec!["--auto".to_string(), "a b".to_string()])
            );
        }

        assert!(
            run_route_command(
                true,
                &paths,
                &mut config,
                RouteCommands::SetAgentArgs {
                    agent: "not-an-agent".into(),
                    args_json: "[]".into(),
                },
            )
            .is_err()
        );

        run_route_command(
            true,
            &paths,
            &mut config,
            RouteCommands::SetAgentArgs {
                agent: "kimi-cli".into(),
                args_json: "[]".into(),
            },
        )
        .unwrap();
        assert!(
            !config
                .routing
                .agent_args
                .contains_key(&ManagedAgentId::KimiCli)
        );
        assert!(config.routing.is_empty());
        assert!(
            PreenConfig::load_or_default(&paths)
                .unwrap()
                .routing
                .agent_args
                .is_empty()
        );
    }
}
