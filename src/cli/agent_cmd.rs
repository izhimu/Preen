//! `preen agent` CLI subcommands: list/scan executables & user directories, inspect details,
//! uninstall, and clean user data.

use anyhow::{Result, bail};
use clap::Subcommand;
use serde_json::json;

use crate::{
    core::{
        agent_lifecycle::{
            AgentCleanMode, AgentUninstallOptions, plan_or_clean_agent_data,
            plan_or_uninstall_agent,
        },
        agent_manager::{
            AgentInventoryItem, AgentPresence, ManagedAgentId, format_bytes, scan_agent_inventory,
        },
        apply::detach_agent_bindings,
        registry::{OwnershipLedger, PreenConfig},
    },
    i18n::Language,
    platform::PreenPaths,
};

#[derive(Debug, Subcommand)]
pub enum AgentCommands {
    /// 扫描并列出本机主流 AI Agent 的可执行文件、安装渠道、版本与用户目录占用
    List {
        /// 一并列出未检出命令且无残留目录的 Agent
        #[arg(long)]
        all: bool,
        /// 仅列出命令已卸载但仍留有用户数据目录的残留项
        #[arg(long)]
        residual: bool,
        /// 跳过 `--version` 子进程版本探测（毫秒级纯目录与命令扫描）
        #[arg(long)]
        fast: bool,
    },
    /// 查看单个指定 Agent 的可执行路径、多副本阴影检测与各用户目录体积明细
    Info {
        /// Agent 名称或命令名（如 claude, codex, gemini, kimi, opencode, pi, omp, openclaw）
        name: String,
    },
    /// 卸载指定 Agent 的可执行文件或全局包（默认保留用户配置，加 `--purge` 彻底清除）
    Uninstall {
        /// Agent 名称或命令名
        name: String,
        /// 一并彻底清除该 Agent 的用户配置、会话与缓存数据
        #[arg(long)]
        purge: bool,
        /// 仅预览卸载命令与将被移除的路径，不实际修改系统
        #[arg(long)]
        dry_run: bool,
    },
    /// 清理指定 Agent 的缓存、日志、会话历史或重置全部用户目录
    Clean {
        /// Agent 名称或命令名（与 `--all` 二选一）
        name: Option<String>,
        /// 批量对所有检出/残留 Agent 执行常规缓存与日志瘦身
        #[arg(long)]
        all: bool,
        /// 常规瘦身时一并清理历史会话与对话记录数据库
        #[arg(long)]
        include_sessions: bool,
        /// 完全重置该 Agent 的全部用户配置与数据（自动备份核心小配置文件，安全解绑技能符号链接）
        #[arg(long)]
        full_reset: bool,
        /// 在 `--full-reset` 下连同工作区目录（如 `~/.openclaw/workspace`）一并清理
        #[arg(long)]
        include_workspaces: bool,
        /// 仅预览将清理的目录与预计释放空间，不实际删除
        #[arg(long)]
        dry_run: bool,
    },
}

fn resolve_target_agent(raw: &str, loc: Language) -> Result<ManagedAgentId> {
    ManagedAgentId::from_cli_name(raw).ok_or_else(|| {
        let supported = ManagedAgentId::ALL
            .iter()
            .map(|a| a.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        anyhow::anyhow!(match loc {
            Language::ZhCn => format!("未知 Agent `{raw}`（支持：{supported}）"),
            Language::EnUs => format!("Unknown agent `{raw}` (supported: {supported})"),
        })
    })
}

pub fn run_agent_command(cli_json: bool, paths: &PreenPaths, action: AgentCommands) -> Result<()> {
    let loc = Language::current();

    match action {
        AgentCommands::List {
            all,
            residual,
            fast,
        } => {
            let snap = scan_agent_inventory(paths, !fast);
            let rows: Vec<&AgentInventoryItem> = snap
                .items
                .iter()
                .filter(|item| {
                    if residual {
                        item.presence == AgentPresence::ResidualDataOnly
                    } else if all {
                        true
                    } else {
                        item.presence != AgentPresence::NotInstalled
                    }
                })
                .collect();

            if cli_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "scanned_at": snap.scanned_at,
                        "installed_count": snap.installed_count,
                        "residual_count": snap.residual_count,
                        "total_data_bytes": snap.total_data_bytes,
                        "total_reclaimable_slim_bytes": snap.total_reclaimable_slim_bytes,
                        "agents": rows,
                    }))?
                );
                return Ok(());
            }

            println!(
                "{}",
                match loc {
                    Language::ZhCn => format!(
                        "已检出 {} 款已安装 Agent，{} 款残留用户数据（共占用 {}，常规可瘦身 {}）：",
                        snap.installed_count,
                        snap.residual_count,
                        format_bytes(snap.total_data_bytes),
                        format_bytes(snap.total_reclaimable_slim_bytes),
                    ),
                    Language::EnUs => format!(
                        "Detected {} installed agent(s), {} residual data folder(s) (total {}, slim-reclaimable {}):",
                        snap.installed_count,
                        snap.residual_count,
                        format_bytes(snap.total_data_bytes),
                        format_bytes(snap.total_reclaimable_slim_bytes),
                    ),
                }
            );

            for item in rows {
                let status = item.presence.label_localized(loc);
                let channel = item
                    .primary_channel()
                    .map(|c| c.label_localized(loc))
                    .unwrap_or("-");
                let ver = item.active_version().unwrap_or("-");
                let bin_disp = item
                    .primary_binary()
                    .map(|b| paths.shorten_home(&b.path))
                    .unwrap_or_else(|| "-".to_string());
                println!(
                    "  {:<15} [{:<8}] {:<12} {:<14} {:>9}  {}",
                    item.id.as_str(),
                    status,
                    channel,
                    ver,
                    format_bytes(item.total_data_bytes),
                    bin_disp
                );
            }
        }
        AgentCommands::Info { name } => {
            let target = resolve_target_agent(&name, loc)?;
            let snap = scan_agent_inventory(paths, true);
            let item = snap.get(target).expect("agent exists in static catalog");

            if cli_json {
                println!("{}", serde_json::to_string_pretty(item)?);
                return Ok(());
            }

            println!(
                "{} ({}) — {}",
                item.id.display_name(),
                item.id.as_str(),
                item.presence.label_localized(loc)
            );
            println!("  {}", item.id.summary_localized(loc));
            if item.binaries.is_empty() {
                println!(
                    "  {}",
                    loc.tr("可执行文件: 未检出", "Executables: none detected")
                );
            } else {
                for (idx, b) in item.binaries.iter().enumerate() {
                    let tag = if idx == 0 { "primary" } else { "shadow" };
                    println!(
                        "  bin[{tag}]: {} ({}{})",
                        paths.shorten_home(&b.path),
                        b.channel.label_localized(loc),
                        b.version
                            .as_deref()
                            .map(|v| format!(", v{v}"))
                            .unwrap_or_default()
                    );
                }
            }
            println!(
                "  {}: {} ({}: {})",
                loc.tr("用户数据总计", "Total user data"),
                format_bytes(item.total_data_bytes),
                loc.tr("常规缓存可释放", "Safe slim reclaimable"),
                format_bytes(item.reclaimable_slim_bytes)
            );
            for dp in &item.data_paths {
                if dp.exists {
                    println!(
                        "    - [{}] {}: {}",
                        dp.category.label_localized(loc),
                        paths.shorten_home(&dp.path),
                        format_bytes(dp.size_bytes)
                    );
                }
            }
        }
        AgentCommands::Uninstall {
            name,
            purge,
            dry_run,
        } => {
            let id = resolve_target_agent(&name, loc)?;
            let snap = scan_agent_inventory(paths, false);
            let item = snap.get(id).expect("catalog item");
            let out = plan_or_uninstall_agent(
                paths,
                item,
                AgentUninstallOptions {
                    purge_user_data: purge,
                    dry_run,
                },
            );
            if !dry_run
                && out.ok
                && let Some(adapter_id) = id.linked_adapter()
                && let (Ok(mut cfg), Ok(mut led)) = (
                    PreenConfig::load_or_default(paths),
                    OwnershipLedger::load_or_default(paths),
                )
            {
                let _ = detach_agent_bindings(paths, &mut cfg, &mut led, adapter_id);
            }
            if cli_json {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!(
                    "[{}] {}",
                    out.agent.as_str(),
                    match loc {
                        Language::ZhCn => &out.summary_zh,
                        Language::EnUs => &out.summary_en,
                    }
                );
                if !out.output_log.is_empty() {
                    println!("{}", out.output_log);
                }
            }
            if !out.ok {
                bail!(
                    "{}",
                    match loc {
                        Language::ZhCn => out.summary_zh,
                        Language::EnUs => out.summary_en,
                    }
                );
            }
        }
        AgentCommands::Clean {
            name,
            all,
            include_sessions,
            full_reset,
            include_workspaces,
            dry_run,
        } => {
            if all && full_reset {
                bail!(
                    "{}",
                    loc.tr(
                        "安全限制：`--full-reset` 不允许与 `--all` 同时使用，请针对单个 Agent 执行重置。",
                        "Safety guard: `--full-reset` cannot be combined with `--all`; reset one agent at a time."
                    )
                );
            }
            let mode = if full_reset {
                AgentCleanMode::FullReset { include_workspaces }
            } else {
                AgentCleanMode::SafeSlim { include_sessions }
            };

            let snap = scan_agent_inventory(paths, false);
            let targets: Vec<&AgentInventoryItem> = if all {
                snap.items
                    .iter()
                    .filter(|i| i.total_data_bytes > 0)
                    .collect()
            } else if let Some(raw) = name {
                let id = resolve_target_agent(&raw, loc)?;
                vec![snap.get(id).expect("catalog item")]
            } else {
                bail!(
                    "{}",
                    loc.tr(
                        "请指定要清理的 Agent 名称或使用 `--all`",
                        "Specify an agent name or pass `--all`"
                    )
                );
            };

            let outcomes: Vec<_> = targets
                .into_iter()
                .map(|item| {
                    let out = plan_or_clean_agent_data(paths, item, mode, dry_run);
                    if !dry_run
                        && full_reset
                        && out.ok
                        && let Some(adapter_id) = item.id.linked_adapter()
                    {
                        let _ = crate::core::registry::with_locked_registry_and_ledger(
                            paths,
                            |cfg, led| detach_agent_bindings(paths, cfg, led, adapter_id),
                        );
                    }
                    out
                })
                .collect();

            if cli_json {
                println!("{}", serde_json::to_string_pretty(&outcomes)?);
            } else {
                for out in &outcomes {
                    println!(
                        "[{}] {}",
                        out.agent.as_str(),
                        match loc {
                            Language::ZhCn => &out.summary_zh,
                            Language::EnUs => &out.summary_en,
                        }
                    );
                    if !out.output_log.is_empty() {
                        println!("{}", out.output_log);
                    }
                }
            }
            if outcomes.iter().any(|o| !o.ok) {
                return Err(crate::cli::SilentExitError(1).into());
            }
        }
    }

    Ok(())
}
