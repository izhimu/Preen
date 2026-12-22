//! CLI subcommands for AI Providers & Quota reporting (`preen provider`, `preen quota`),
//! Deterministic Role Routing (`preen route`), and Stage DAG Workflows (`preen flow`).

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    io::{self, IsTerminal, Read},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use clap::Subcommand;
use serde_json::json;

use crate::{
    core::{
        agent_manager::{ManagedAgentId, scan_agent_presence_fast},
        apply::inspect_host_agents,
        model::{AgentId, SkillEntry, SkillSource},
        provider_quota::{
            ModelConfig, ProbeJsonPayload, ProviderConfig, QuotaHealthLevel, QuotaLedger,
            QuotaWindowKind, RoleCandidateRule, RoutingRoleConfig, WorkflowBackendKind,
            format_countdown, parse_compact_duration, resolve_role_route,
            run_provider_probe_command, validate_model_id,
        },
        registry::{OwnershipLedger, PreenConfig},
        workflow::{
            WorkflowDefinition, advance_workflow_run, approve_current_stage_checked,
            build_stage_dispatch, delete_managed_workflow, execute_current_stage_headless,
            import_workflow_toml_file, load_flow_run_state, load_workflow_definition,
            new_blank_workflow_definition, record_active_flow_pointer_best_effort,
            save_workflow_definition, scan_workflows_store, set_workflow_agent_enabled,
            start_workflow_run, sync_global_routing_policy_skill,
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
    /// 切换全局工作流执行后端（`direct-cli` | `host-native` | `custom-bridge`）及可选外部编排桥模板
    Backend {
        /// 执行后端模式：`direct-cli` | `host-native` | `custom-bridge`
        mode: String,
        /// 当为 `custom-bridge` 时的外部命令模板（支持 `{agent}`, `{model}`, `{prompt_file}`, `{cwd}`, `{worktree}`）
        #[arg(long)]
        template: Option<String>,
    },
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
        /// 调用客户端标识（如 codex, omp, claude, antigravity, opencode, gemini）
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
    /// 在指定客户端上编译并启用工作流触发入口（自动适配 `.js` / `.toml` / `.md` / 手动型 `SKILL.md`）
    Enable {
        /// 工作流 ID（如 spec-driven-dev）
        id: String,
        /// 目标客户端（如 `detected`, `claude,codex,gemini,opencode,antigravity,cursor`）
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
        /// 目标项目目录（默认当前工作目录）
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// 查看指定工作流运行实例的当前阶段、路由选型与门禁状态
    Status {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// 人工确认并解锁当前阶段的人工审批门禁（`require_approval = true`）
    Approve {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// 校验当前阶段产物契约与测试门禁，通过后推进至下一阶段（测试失败自动按 `on_fail_goto` 打回！）
    Next {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
    },
    /// 使用内置 `DirectCli`（或已配置的 `CustomBridge`）无头执行当前阶段任务，自带 429 自动冷却捕获
    StepRun {
        slug: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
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
        RouteCommands::Backend { mode, template } => {
            config.routing.backend = mode.parse::<WorkflowBackendKind>()?;
            if let Some(tpl) = template {
                config.routing.bridge_command_template =
                    (!tpl.trim().is_empty()).then(|| tpl.trim().to_string());
            }
            config.save(paths)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "updated",
                        "backend": config.routing.backend,
                        "bridge_command_template": config.routing.bridge_command_template,
                    }))?
                );
            } else {
                println!(
                    "✓ 已切换工作流执行后端为 `{}`。",
                    config.routing.backend.as_str()
                );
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
                let backend = config.routing.backend;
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
                        backend,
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
            let backend = config.routing.backend;
            delete_managed_workflow(
                paths,
                &id,
                &mut config.workflows,
                &mut ledger.managed_workflows,
                backend,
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
        FlowCommands::Start {
            workflow,
            slug,
            task,
            cwd,
        } => {
            let ws = resolve_cwd(cwd)?;
            let def = ensure_workflow_loaded(&workflow, config)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = start_workflow_run(
                &ws,
                &def,
                &slug,
                &task,
                &eff_prov,
                &eff_models,
                &eff_routing,
                &quota,
                &inv,
            )?;
            record_active_flow_pointer_best_effort(Some(paths), &ws, &slug, false);
            print_flow_dispatch(as_json, &disp)?;
        }
        FlowCommands::Status { slug, cwd } => {
            let ws = resolve_cwd(cwd)?;
            let state = load_flow_run_state(&ws, &slug)?;
            let def = ensure_workflow_loaded(&state.workflow_id, config)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = build_stage_dispatch(
                &ws,
                &def,
                &state,
                &eff_prov,
                &eff_models,
                &eff_routing,
                &quota,
                &inv,
            )?;
            print_flow_dispatch(as_json, &disp)?;
        }
        FlowCommands::Approve { slug, cwd } => {
            let is_ai_subshell = [
                "CLAUDECODE",
                "CLAUDE_CODE_ENTRYPOINT",
                "CODEX_SANDBOX",
                "CODEX_THREAD_ID",
                "ANTIGRAVITY_AGENT",
                "GEMINI_CLI",
                "OPENCODE",
            ]
            .iter()
            .any(|k| env::var_os(k).is_some_and(|v| !v.is_empty()));
            if is_ai_subshell || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                bail!(
                    "拒绝非人工审批：`preen flow approve` 必须由人类用户在交互式终端亲自执行，或在 Preen 桌面端点击「批准当前阶段」（严禁 AI Agent 在后台子进程中自动绕过人工审批门禁）"
                );
            }
            let ws = resolve_cwd(cwd)?;
            let prev = load_flow_run_state(&ws, &slug)?;
            let def = ensure_workflow_loaded(&prev.workflow_id, config)?;
            let state = approve_current_stage_checked(&ws, &def, &slug)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "approved",
                        "slug": slug,
                        "stage_index": state.current_stage_index,
                        "stage_id": state.current_stage_id,
                    }))?
                );
            } else {
                println!(
                    "✓ 已批准工作流实例 `{slug}` 的当前阶段，可运行 `preen flow next {slug}` 推进。"
                );
            }
        }
        FlowCommands::Next { slug, cwd } => {
            let ws = resolve_cwd(cwd)?;
            let prev = load_flow_run_state(&ws, &slug)?;
            let def = ensure_workflow_loaded(&prev.workflow_id, config)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = advance_workflow_run(
                paths,
                &ws,
                &def,
                &slug,
                &eff_prov,
                &eff_models,
                &eff_routing,
                &quota,
                &inv,
            )?;
            print_flow_dispatch(as_json, &disp)?;
        }
        FlowCommands::StepRun { slug, cwd } => {
            let ws = resolve_cwd(cwd)?;
            let state = load_flow_run_state(&ws, &slug)?;
            let def = ensure_workflow_loaded(&state.workflow_id, config)?;
            let quota = QuotaLedger::load_or_default(paths)?;
            let inv = scan_agent_presence_fast(paths);
            let disp = build_stage_dispatch(
                &ws,
                &def,
                &state,
                &eff_prov,
                &eff_models,
                &eff_routing,
                &quota,
                &inv,
            )?;
            let output = execute_current_stage_headless(
                paths,
                &ws,
                &disp,
                eff_routing.bridge_command_template.as_deref(),
            )?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": "executed",
                        "slug": slug,
                        "stage_id": disp.stage_id,
                        "agent": disp.resolved_route.as_ref().map(|r| r.agent),
                        "output": output,
                    }))?
                );
            } else {
                println!("{output}");
            }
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
    let backend = config.routing.backend;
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
            backend,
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
        if let Some(ref r) = disp.resolved_route {
            println!(
                "  路由裁决: {} · 模型: {} [后端: {}]",
                r.agent.display_name(),
                r.model.as_deref().unwrap_or("默认"),
                disp.backend.as_str()
            );
        }
        if let Some(ref blocker) = disp.blocker {
            println!("  ⚠ 门禁提示: {blocker}");
        } else {
            println!("  执行指令: {}", disp.rendered_instruction);
        }
    }
    Ok(())
}
