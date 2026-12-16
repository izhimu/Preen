//! Command-line interface for Preen (`preen`, `preen scan`, `preen skill`, `preen mcp`, `preen doctor`).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::json;

use crate::{
    core::{
        apply::{
            delete_managed_mcp, delete_managed_skill, scan_host_agents, set_mcp_agents_enabled,
            set_skill_agents_enabled, upsert_managed_mcp,
        },
        mcp_probe::probe_mcp_server,
        model::{AgentId, McpServerEntry, McpTransport},
        registry::{OwnershipLedger, PreenConfig},
        skill_store::{create_new_skill, import_local_skill_dir, inspect_skill},
    },
    platform::PreenPaths,
};

#[derive(Debug, Parser)]
#[command(
    name = "preen",
    version,
    about = "本地多 AI 客户端 Skills 与 MCP 服务集中管理工具"
)]
pub struct Cli {
    /// 以结构化 JSON 输出执行结果
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// 扫描本机已安装的 Agent 客户端（Claude Code / Codex / Gemini CLI / Cursor）
    Scan {
        /// 自动将外部未纳管的现有 Skills 与 MCP 服务去重收编至 Preen
        #[arg(long)]
        import: bool,
        /// 仅针对指定 Agent 扫描或收编（如 claude, codex, gemini, cursor）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 管理本地 Skills 技能仓库与按 Agent 启停
    Skill {
        #[command(subcommand)]
        action: SkillCommands,
    },
    /// 管理本地 MCP 服务定义与按 Agent 无损启停
    Mcp {
        #[command(subcommand)]
        action: McpCommands,
    },
    /// 按需探测已注册 MCP 服务的握手连通性与上下文 Schema Token 占用
    Doctor {
        /// 可选：仅探测单个指定 MCP 服务名称
        name: Option<String>,
        /// 单个服务握手超时时间（秒）
        #[arg(long, default_value_t = 8)]
        timeout_secs: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillCommands {
    /// 列出全部已纳管的本地 Skills 及各 Agent 启用状态
    List,
    /// 导入包含 SKILL.md 的本地目录到 Preen 统一仓库
    Import {
        path: PathBuf,
        #[arg(long)]
        id: Option<String>,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        /// 导入后立即在指定 Agent 上启用（逗号分隔，如 claude,codex）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 在统一技能仓库中新建一个标准 SKILL.md 模板
    New {
        id: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
    },
    /// 针对指定 Agent 即时启用某个 Skill（建立符号链接或副本）
    Enable {
        name: String,
        #[arg(long)]
        agent: String,
    },
    /// 针对指定 Agent 即时停用某个 Skill（移除符号链接或托管副本）
    Disable {
        name: String,
        #[arg(long)]
        agent: String,
    },
    /// 移除已纳管的 Skill（先自动从已启用的 Agent 卸载）
    Remove {
        name: String,
        /// 同时删除统一仓库中的技能文件
        #[arg(long)]
        purge: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum McpCommands {
    /// 列出全部已纳管的 MCP 服务及各 Agent 启用状态
    List,
    /// 新增或更新一个 MCP 服务定义
    Add {
        name: String,
        /// 传输协议：stdio | http | sse
        #[arg(long, default_value = "stdio")]
        transport: String,
        /// Stdio 模式的启动命令
        #[arg(long)]
        command: Option<String>,
        /// Stdio 模式的命令参数（可多次传入或逗号分隔）
        #[arg(long, value_delimiter = ',')]
        args: Vec<String>,
        /// HTTP / SSE 模式的端点 URL
        #[arg(long)]
        url: Option<String>,
        /// 环境变量键值对（KEY=VALUE，可重复指定）
        #[arg(long = "env")]
        envs: Vec<String>,
        /// HTTP 请求头键值对（KEY=VALUE，可重复指定）
        #[arg(long = "header")]
        headers: Vec<String>,
        /// 新增后立即在指定 Agent 上启用（逗号分隔，如 claude,codex,gemini）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 针对指定 Agent 即时启用某个 MCP 服务（无损原位写入配置）
    Enable {
        name: String,
        #[arg(long)]
        agent: String,
    },
    /// 针对指定 Agent 即时停用某个 MCP 服务（仅移除托管键）
    Disable {
        name: String,
        #[arg(long)]
        agent: String,
    },
    /// 移除已纳管的 MCP 服务（自动从所有已启用 Agent 配置中清理）
    Remove {
        name: String,
    },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        None => launch_default_entry(cli.json),
        Some(cmd) => execute_command(cmd, cli.json),
    }
}

fn launch_default_entry(as_json: bool) -> Result<()> {
    #[cfg(feature = "gui")]
    {
        if !as_json {
            return crate::gui::run_desktop();
        }
    }
    let paths = PreenPaths::resolve()?;
    let mut config = PreenConfig::load_or_default(&paths)?;
    let mut ledger = OwnershipLedger::load_or_default(&paths)?;
    let report = scan_host_agents(&paths, &mut config, &mut ledger, None)?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "Preen v{}（当前为纯命令行构建；使用 `preen --help` 查看管理子命令）",
            env!("CARGO_PKG_VERSION")
        );
        print_scan_report(&paths, &report);
    }
    Ok(())
}

fn execute_command(cmd: Commands, as_json: bool) -> Result<()> {
    let paths = PreenPaths::resolve()?;
    paths.ensure_base_dirs()?;
    let mut config = PreenConfig::load_or_default(&paths)?;
    let mut ledger = OwnershipLedger::load_or_default(&paths)?;

    match cmd {
        Commands::Scan { import, agent } => {
            let scope = match agent {
                Some(raw) => Some(raw.parse::<AgentId>()?),
                None => None,
            };
            let filter = if import { Some(scope) } else { None };
            let report = scan_host_agents(&paths, &mut config, &mut ledger, filter)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_scan_report(&paths, &report);
            }
        }
        Commands::Skill { action } => match action {
            SkillCommands::List => {
                let items: Vec<_> = config
                    .skills
                    .iter()
                    .map(|(id, entry)| inspect_skill(&paths, id, entry))
                    .collect();
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&items)?);
                } else if items.is_empty() {
                    println!("当前尚未纳管任何 Skill（可运行 `preen scan --import` 或 `preen skill import <dir>`）。");
                } else {
                    for item in items {
                        let agents = format_agents(&item.agents);
                        println!("• {:<24} [{}] — {}", item.id, agents, item.summary);
                    }
                }
            }
            SkillCommands::Import {
                path,
                id,
                tags,
                agent,
            } => {
                let (skill_id, entry) =
                    import_local_skill_dir(&paths, &path, id.as_deref(), tags)?;
                config.skills.insert(skill_id.clone(), entry);
                config.save(&paths)?;
                if let Some(agent_csv) = agent {
                    let targets = AgentId::parse_list(&agent_csv)?;
                    set_skill_agents_enabled(
                        &paths,
                        &mut config,
                        &mut ledger,
                        &skill_id,
                        &targets,
                        true,
                    )?;
                }
                emit_status(as_json, "imported", &skill_id, &config.skills[&skill_id].agents)?;
            }
            SkillCommands::New {
                id,
                description,
                tags,
            } => {
                let (skill_id, entry) = create_new_skill(&paths, &id, &description, "", tags)?;
                config.skills.insert(skill_id.clone(), entry);
                config.save(&paths)?;
                emit_status(as_json, "created", &skill_id, &BTreeSet::new())?;
            }
            SkillCommands::Enable { name, agent } => {
                let targets = AgentId::parse_list(&agent)?;
                set_skill_agents_enabled(&paths, &mut config, &mut ledger, &name, &targets, true)?;
                emit_status(as_json, "enabled", &name, &config.skills[&name].agents)?;
            }
            SkillCommands::Disable { name, agent } => {
                let targets = AgentId::parse_list(&agent)?;
                set_skill_agents_enabled(&paths, &mut config, &mut ledger, &name, &targets, false)?;
                emit_status(as_json, "disabled", &name, &config.skills[&name].agents)?;
            }
            SkillCommands::Remove { name, purge } => {
                delete_managed_skill(&paths, &mut config, &mut ledger, &name, purge)?;
                emit_status(as_json, "removed", &name, &BTreeSet::new())?;
            }
        },
        Commands::Mcp { action } => match action {
            McpCommands::List => {
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&config.mcp_servers)?);
                } else if config.mcp_servers.is_empty() {
                    println!("当前尚未纳管任何 MCP 服务（可运行 `preen scan --import` 或 `preen mcp add`）。");
                } else {
                    for (id, entry) in &config.mcp_servers {
                        println!(
                            "• {:<22} ({:<5}) [{}] — {}",
                            id,
                            entry.transport.as_str(),
                            format_agents(&entry.agents),
                            entry.endpoint_summary()
                        );
                    }
                }
            }
            McpCommands::Add {
                name,
                transport,
                command,
                args,
                url,
                envs,
                headers,
                agent,
            } => {
                let transport = transport.parse::<McpTransport>()?;
                let agents = match agent {
                    Some(csv) => AgentId::parse_list(&csv)?,
                    None => BTreeSet::new(),
                };
                let entry = McpServerEntry {
                    transport,
                    command,
                    args,
                    env: parse_kv_pairs(&envs)?,
                    url,
                    headers: parse_kv_pairs(&headers)?,
                    agents,
                    description: None,
                };
                upsert_managed_mcp(&paths, &mut config, &mut ledger, &name, entry)?;
                emit_status(as_json, "upserted", &name, &config.mcp_servers[&name].agents)?;
            }
            McpCommands::Enable { name, agent } => {
                let targets = AgentId::parse_list(&agent)?;
                set_mcp_agents_enabled(&paths, &mut config, &mut ledger, &name, &targets, true)?;
                emit_status(as_json, "enabled", &name, &config.mcp_servers[&name].agents)?;
            }
            McpCommands::Disable { name, agent } => {
                let targets = AgentId::parse_list(&agent)?;
                set_mcp_agents_enabled(&paths, &mut config, &mut ledger, &name, &targets, false)?;
                emit_status(as_json, "disabled", &name, &config.mcp_servers[&name].agents)?;
            }
            McpCommands::Remove { name } => {
                delete_managed_mcp(&paths, &mut config, &mut ledger, &name)?;
                emit_status(as_json, "removed", &name, &BTreeSet::new())?;
            }
        },
        Commands::Doctor { name, timeout_secs } => {
            let timeout = Duration::from_secs(timeout_secs.clamp(1, 60));
            let targets: Vec<(String, McpServerEntry)> = match name {
                Some(target) => {
                    let entry = config
                        .mcp_servers
                        .get(&target)
                        .cloned()
                        .with_context(|| format!("未找到已纳管的 MCP 服务 `{target}`"))?;
                    vec![(target, entry)]
                }
                None => config
                    .mcp_servers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            };

            let reports: Vec<_> = targets
                .iter()
                .map(|(id, entry)| probe_mcp_server(id, entry, timeout))
                .collect();

            if as_json {
                println!("{}", serde_json::to_string_pretty(&reports)?);
            } else if reports.is_empty() {
                println!("暂无已纳管的 MCP 服务可供检测。");
            } else {
                for rep in &reports {
                    if rep.ok {
                        println!(
                            "✓ {:<20} {:>4}ms · {:>2} tools · ~{} tokens",
                            rep.server_id,
                            rep.latency_ms,
                            rep.tools.len(),
                            rep.estimated_tokens
                        );
                    } else {
                        println!(
                            "✗ {:<20} {:>4}ms · 握手失败：{}",
                            rep.server_id,
                            rep.latency_ms,
                            rep.error.as_deref().unwrap_or("未知错误")
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

fn parse_kv_pairs(raw_pairs: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for item in raw_pairs {
        let Some((k, v)) = item.split_once('=') else {
            bail!("键值对格式需为 KEY=VALUE：`{item}`");
        };
        let key = k.trim();
        if key.is_empty() {
            bail!("键名不能为空：`{item}`");
        }
        map.insert(key.to_owned(), v.to_owned());
    }
    Ok(map)
}

fn format_agents(agents: &BTreeSet<AgentId>) -> String {
    if agents.is_empty() {
        "未启用".to_string()
    } else {
        agents
            .iter()
            .map(|a| a.short_alias())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn emit_status(
    as_json: bool,
    status: &str,
    id: &str,
    agents: &BTreeSet<AgentId>,
) -> Result<()> {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status": status,
                "id": id,
                "agents": agents,
            }))?
        );
    } else {
        println!("已完成 {status}: `{id}`（当前启用 Agent：{}）", format_agents(agents));
    }
    Ok(())
}

fn print_scan_report(paths: &PreenPaths, report: &crate::core::apply::HostScanReport) {
    if !report.imported_skills.is_empty() || !report.imported_mcps.is_empty() {
        println!(
            "已收编 Skills {} 项、MCP 服务 {} 项。",
            report.imported_skills.len(),
            report.imported_mcps.len()
        );
    }
    for s in &report.agents {
        let state_str = if s.detected { "已就绪" } else { "未检出" };
        println!(
            "• {:<12} ({}) — 托管: {} Skills / {} MCP · 外部未纳管: {} Skills / {} MCP · {}",
            s.display_name,
            state_str,
            s.managed_skills.len(),
            s.managed_mcps.len(),
            s.unmanaged_skills.len(),
            s.unmanaged_mcps.len(),
            paths.shorten_home(&s.config_path),
        );
    }
}
