//! Command-line interface for Preen (`preen`, `preen scan`, `preen auto`/`sync`, `preen agent`,
//! `preen skill`, `preen mcp`, `preen backup`, `preen doctor`, `preen update`).

pub mod agent_cmd;
pub mod flow_cmd;

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::json;

use crate::{
    adapters::adapter_for,
    core::{
        apply::{
            consolidate_all_external_skills_to_store, consolidate_skill_to_standard_store,
            delete_managed_mcp, delete_managed_skill, execute_auto_configure, inspect_host_agents,
            install_or_update_builtin_preen_skill, scan_host_agents, set_mcp_agents_enabled,
            set_skill_agents_enabled, update_managed_git_skill, upsert_managed_mcp,
        },
        model::{
            AgentId, AgentScope, AutoConfigureOptions, ConflictStrategy, DetectionStatus,
            McpServerEntry, McpTransport, SkillSourceDirKind, SkillTarget,
        },
        registry::{OwnershipLedger, PreenConfig, with_locked_registry_and_ledger},
        skill_catalog::{build_skill_catalog, builtin_skill_directories},
        skill_store::{
            BUILTIN_PREEN_SKILL_ID, create_new_skill, import_git_skill, import_local_skill_dir,
            inspect_skill_detailed,
        },
        skill_sync::{
            AdoptMode, adopt_external_skill, detect_skill_drift, reconcile_skill_drift_scoped,
            set_skill_target_enabled,
        },
    },
    platform::{PreenPaths, acquire_exclusive_file_lock, expand_tilde},
    update::{RELEASES_PAGE, UpdatePhase, Updater},
};

/// Marker error signalling that structured output has already been printed and the process should
/// exit directly with the enclosed non-zero status code without emitting a duplicate error frame.
#[derive(Debug)]
pub struct SilentExitError(pub i32);

impl std::fmt::Display for SilentExitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "exit code {}", self.0)
    }
}

impl std::error::Error for SilentExitError {}

#[derive(Debug, Parser)]
#[command(
    name = "Preen",
    bin_name = "preen",
    version,
    about = "本地多 AI 客户端 Skills 与 MCP 服务集中管理工具"
)]
pub struct Cli {
    /// 以结构化 JSON 输出执行结果
    #[arg(long, global = true)]
    pub json: bool,

    /// 界面与输出语言（`zh-CN` / `en-US`，默认读取 `PREEN_LANG` 或 `ui.toml`）
    #[arg(long, global = true)]
    pub lang: Option<String>,

    /// Internal capability probe returning exit code 0 when compiled with the native GPUI desktop feature
    #[arg(long, hide = true)]
    pub has_gui: bool,

    /// 在 Linux 桌面环境注册应用图标与 `.desktop` 启动器入口
    #[cfg(target_os = "linux")]
    #[arg(long)]
    pub install_desktop: bool,

    /// Internal restart handoff flag waiting for the previous desktop process to exit
    #[cfg(unix)]
    #[arg(long, hide = true)]
    pub after_update: bool,

    /// Internal Windows restart handoff flag waiting for the previous desktop PID to exit
    #[cfg(windows)]
    #[arg(long, hide = true)]
    pub after_update_pid: Option<u32>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// 扫描本机已安装的 17 大主流 AI Agent 客户端及漂移/未纳管资产
    Scan {
        /// 自动将外部未纳管的现有 Skills 与 MCP 服务安全去重导入至 Preen
        #[arg(long)]
        import: bool,
        /// 仅针对指定 Agent 扫描或导入（如 claude, codex, gemini, kimi, omp, pi, cursor, antigravity, vscode, roo, zed, trae, kiro）
        #[arg(long)]
        agent: Option<String>,
        /// 展示详细的检出状态、多宿主路径、漂移条目、禁用项与解析错误
        #[arg(long, short)]
        verbose: bool,
    },
    /// 一键自动检测、无损去重导入与同步配置（别名 `sync`）
    #[command(visible_alias = "sync")]
    Auto {
        /// 仅预览变更计划与冲突，不写入任何磁盘文件
        #[arg(long)]
        dry_run: bool,
        /// 将全部已纳管 Skills 与 MCP 分发同步至所有已检出且兼容的客户端
        #[arg(long)]
        distribute: bool,
        /// 目标范围：`detected`（默认）、`all` 或逗号分隔的客户端名
        #[arg(long, default_value = "detected")]
        agent: String,
        /// 冲突处理策略：`skip`（默认）| `rename` | `prefer-preen` | `prefer-agent`
        #[arg(long, default_value = "skip")]
        on_conflict: String,
        /// 一并登记宿主配置中已禁用的 MCP（保持未启用状态）
        #[arg(long)]
        include_disabled: bool,
    },
    /// 自动扫描并管理本机 AI Agent（claude、codex、gemini、kimi、opencode、pi、omp、openclaw 等命令与用户目录：卸载与数据清理）
    Agent {
        #[command(subcommand)]
        action: agent_cmd::AgentCommands,
    },
    /// 管理本地、外部源、通用目录与 Git 远程 Skills 技能仓库及按 Agent 启停
    Skill {
        #[command(subcommand)]
        action: SkillCommands,
    },
    /// 管理本地 MCP 服务定义与按 Agent 无损启停
    Mcp {
        #[command(subcommand)]
        action: McpCommands,
    },
    /// 查看或恢复宿主 Agent 配置文件的写前滚动备份快照
    Backup {
        #[command(subcommand)]
        action: BackupCommands,
    },
    /// 按需探测已注册 MCP 服务的握手连通性与上下文 Schema Token 占用
    Doctor {
        /// 可选：仅探测单个指定 MCP 服务名称
        name: Option<String>,
        /// 单个服务握手超时时间（秒）
        #[arg(long, default_value_t = 8)]
        timeout_secs: u64,
    },
    /// 管理 AI 供应商订阅池、模型字典与本地探针配置
    Provider {
        #[command(subcommand)]
        action: flow_cmd::ProviderCommands,
    },
    /// 轻量上报或查询供应商/模型实时额度、重置窗口与 429 冷却状态（零守护进程文件锁）
    Quota {
        #[command(subcommand)]
        action: flow_cmd::QuotaCommands,
    },
    /// 按语义角色（fast / design / code / review）执行确定性 Agent 与模型路由裁决
    Route {
        #[command(subcommand)]
        action: flow_cmd::RouteCommands,
    },
    /// 管理确定性阶段门禁 DAG 工作流（探讨 → 文档 → 开发 → 测试回环 → 交付）与跨端编译分发
    #[command(visible_alias = "workflow")]
    Flow {
        #[command(subcommand)]
        action: Box<flow_cmd::FlowCommands>,
    },
    /// 检查 GitHub Releases 最新版本或执行应用内升级
    Update {
        /// 仅检查是否存在新版本，不下载或替换二进制
        #[arg(long)]
        check: bool,
        /// 确认直接下载并安装可用更新（兼容非交互自动化脚本）
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillCommands {
    /// 列出已纳管（或 `--all` / `--external` / `--drifted`）Skills 及其挂载状态
    List {
        /// 列出统一技能目录（包含已纳管与外部发现技能）
        #[arg(long)]
        all: bool,
        /// 仅列出外部发现但尚未纳管的技能
        #[arg(long)]
        external: bool,
        /// 仅列出存在挂载漂移的技能
        #[arg(long)]
        drifted: bool,
    },
    /// 导入包含 SKILL.md 的本地目录或 Git / GitHub 仓库技能
    Import {
        /// 本地目录路径、Git 仓库地址、GitHub 子目录 URL 或 `owner/repo[/subpath]`
        source: String,
        /// Git 仓库内的技能子目录路径（当粘贴 GitHub tree URL 时可自动识别）
        #[arg(long)]
        subpath: Option<String>,
        /// Git 分支或标签名（如 main, v0.2.0）
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// 强制按 Git 仓库拉取（当参数同时匹配本地同名路径时使用）
        #[arg(long)]
        git: bool,
        #[arg(long)]
        id: Option<String>,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        /// 导入后立即启用（支持 claude,codex,universal,detected,all）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 非破坏性纳管外部已发现的技能目录（默认原位链接，传入 `--copy` 复制入库）
    Adopt {
        /// 外部技能 ID（来自 `skill list --external`）或技能目录路径
        target: String,
        /// 复制到 Preen 统一仓库（默认原位保留源目录零拷贝链接）
        #[arg(long)]
        copy: bool,
        /// 可选自定义技能 ID
        #[arg(long)]
        id: Option<String>,
        /// 纳管后立即启用（支持 claude,codex,universal,detected,all）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 修复或预览所有已纳管技能的挂载漂移（`Missing`/`BrokenSymlink`/`StaleCopy`/`OrphanMount`）
    Sync {
        /// 仅同步单个指定技能 ID
        #[arg(long)]
        skill: Option<String>,
        /// 仅预览待修复项，不写入磁盘
        #[arg(long)]
        dry_run: bool,
    },
    /// 从上游 Git 仓库拉取最新提交并更新已纳管的远程 Skill
    Update {
        /// 指定要更新的 Git Skill 名称（或配合 `--all` 更新全部 Git Skills）
        name: Option<String>,
        /// 更新全部 Git 远程源 Skills
        #[arg(long)]
        all: bool,
    },
    /// 查看单个指定 Skill 的完整结构化元信息、`SKILL.md` 正文与附属文件列表
    Show {
        /// 技能 ID（支持已纳管技能或外部已发现技能）
        name: String,
    },
    /// 在统一技能仓库中新建一个标准 SKILL.md（支持 `--body` 或 `--stdin` 直接写入完整指令正文）
    New {
        id: String,
        #[arg(long, default_value = "")]
        description: String,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        /// 直接传入 SKILL.md 的 Markdown 指令正文（与 `--stdin` 二选一）
        #[arg(long)]
        body: Option<String>,
        /// 从标准输入读取 SKILL.md 的 Markdown 指令正文（与 `--body` 二选一）
        #[arg(long)]
        stdin: bool,
        /// 创建后立即启用（支持 Agent 名、`universal`、`detected`、`all`）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 针对指定目标即时启用某个 Skill（支持 Agent 名、`universal`、`detected`、`all`）
    Enable {
        name: String,
        #[arg(long)]
        agent: String,
    },
    /// 针对指定目标即时停用某个 Skill（支持 Agent 名、`universal`、`detected`、`all`）
    Disable {
        name: String,
        #[arg(long)]
        agent: String,
    },
    /// 移除已纳管的 Skill（先自动从 Universal 与已启用 Agent 卸载）
    Remove {
        name: String,
        /// 同时删除统一仓库中的技能文件
        #[arg(long)]
        purge: bool,
    },
    /// 将外部目录或外部软链接（如 `~/.skillshub`）纳管的技能复制固化至默认标准目录 `~/.agents/skills` 并重链各客户端
    Consolidate {
        /// 指定单个技能 ID（或传入 `--all` 批量迁入全部非标准目录技能）
        name: Option<String>,
        /// 批量将全部外部路径/外部软链技能迁入默认标准目录 `~/.agents/skills`
        #[arg(long)]
        all: bool,
    },
    /// 安装或更新 Preen 官方内置 CLI 技能（`~/.agents/skills/preen/SKILL.md`）
    InstallSelf {
        /// 安装后立即启用（如 `detected`, `detected,universal`, `claude,codex`，不传则保留现有挂载并在标准目录生效）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 管理自定义外部技能目录与项目工作区扫描源
    Dir {
        #[command(subcommand)]
        action: SkillDirCommands,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillDirCommands {
    /// 列出全部内置主流技能目录与用户自定义技能目录
    List,
    /// 添加一个自定义外部技能目录或项目工作区
    Add {
        /// 目录路径（支持 `~`）
        path: String,
        /// 可选展示名称
        #[arg(long)]
        label: Option<String>,
        /// 目录类型：`directory`（默认）或 `project`（扫描项目内 `.agents/skills` 等目录）
        #[arg(long, default_value = "directory")]
        kind: String,
        /// 是否递归扫描子目录中的 SKILL.md
        #[arg(long)]
        recursive: bool,
        /// 最大递归深度（1–5）
        #[arg(long, default_value_t = 3)]
        max_depth: u8,
    },
    /// 移除已登记的自定义技能目录
    Remove { id: String },
    /// 启用指定自定义技能目录
    Enable { id: String },
    /// 停用指定自定义技能目录
    Disable { id: String },
}

#[derive(Debug, Subcommand)]
pub enum McpCommands {
    /// 列出全部已纳管的 MCP 服务及各 Agent 启用状态（默认自动掩码敏感环境变量原值）
    List {
        /// 显示未掩码的原始环境变量与请求头值
        #[arg(long)]
        reveal: bool,
    },
    /// 查看单个已纳管 MCP 服务的完整结构化配置（默认自动掩码敏感环境变量原值）
    Show {
        name: String,
        /// 显示未掩码的原始环境变量与请求头值
        #[arg(long)]
        reveal: bool,
    },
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
        #[arg(long, value_delimiter = ',', allow_hyphen_values = true)]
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
        /// 新增后立即启用（支持 claude,codex,cursor,detected,all）
        #[arg(long)]
        agent: Option<String>,
    },
    /// 针对指定 Agent 即时启用某个 MCP 服务（支持 `detected` / `all` / 逗号分隔名）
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
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
pub enum BackupCommands {
    /// 列出所有支持客户端的最新配置文件滚动备份快照
    List,
    /// 将指定客户端的配置文件恢复为最近一次写前备份快照
    Restore {
        /// 客户端名称（如 claude, codex, gemini, kimi, cursor, opencode, cline, vscode, zed）
        agent: String,
    },
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    let initial_lang = cli
        .lang
        .as_deref()
        .and_then(crate::i18n::Language::from_tag)
        .unwrap_or_else(crate::i18n::Language::detect_env);
    initial_lang.set_global();

    if cli.has_gui {
        if cfg!(feature = "gui") {
            return Ok(());
        }
        std::process::exit(1);
    }

    #[cfg(target_os = "linux")]
    if cli.install_desktop {
        crate::platform::desktop_entry::install()?;
        if cli.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "status": "installed" }))?
            );
        } else {
            println!("已完成 Linux 桌面图标与 `.desktop` 启动器注册。");
        }
        return Ok(());
    }

    #[cfg(unix)]
    if cli.after_update {
        crate::update::wait_for_old_desktop()?;
    }

    #[cfg(windows)]
    {
        if let Some(old_pid) = cli.after_update_pid {
            crate::update::wait_for_old_process_pid(old_pid);
        }
        crate::update::cleanup_stale_windows_backups();
    }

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
        print_scan_report(&paths, &report, false);
    }
    Ok(())
}

fn command_holds_immediate_registry_lock(cmd: &Commands) -> bool {
    match cmd {
        Commands::Scan { import, .. } => *import,
        Commands::Auto { dry_run, .. } => !*dry_run,
        Commands::Skill { action } => match action {
            // Read-only or slow network commands (Git Import/Update lock around commit phase only)
            SkillCommands::List { .. }
            | SkillCommands::Show { .. }
            | SkillCommands::Import { .. }
            | SkillCommands::Update { .. } => false,
            SkillCommands::Sync { dry_run, .. } => !*dry_run,
            SkillCommands::Dir { action } => !matches!(action, SkillDirCommands::List),
            SkillCommands::Adopt { .. }
            | SkillCommands::New { .. }
            | SkillCommands::Enable { .. }
            | SkillCommands::Disable { .. }
            | SkillCommands::Remove { .. }
            | SkillCommands::Consolidate { .. }
            | SkillCommands::InstallSelf { .. } => true,
        },
        Commands::Mcp { action } => {
            !matches!(action, McpCommands::List { .. } | McpCommands::Show { .. })
        }
        Commands::Backup { .. }
        | Commands::Doctor { .. }
        | Commands::Agent { .. }
        | Commands::Quota { .. }
        | Commands::Update { .. } => false,
        Commands::Provider { action } => !matches!(action, flow_cmd::ProviderCommands::List),
        Commands::Route { action } => !matches!(
            action,
            flow_cmd::RouteCommands::List | flow_cmd::RouteCommands::Pick { .. }
        ),
        Commands::Flow { action } => matches!(
            action.as_ref(),
            flow_cmd::FlowCommands::Set { .. }
                | flow_cmd::FlowCommands::Enable { .. }
                | flow_cmd::FlowCommands::Disable { .. }
                | flow_cmd::FlowCommands::Remove { .. }
        ),
    }
}

fn execute_command(cmd: Commands, as_json: bool) -> Result<()> {
    let paths = PreenPaths::resolve()?;
    let _reg_guard = if command_holds_immediate_registry_lock(&cmd) {
        Some(acquire_exclusive_file_lock(&paths.registry_lock_path())?)
    } else {
        None
    };
    let mut config = PreenConfig::load_or_default(&paths)?;
    let mut ledger = OwnershipLedger::load_or_default(&paths)?;

    match cmd {
        Commands::Scan {
            import,
            agent,
            verbose,
        } => {
            let scope = match agent {
                Some(raw) => Some(raw.parse::<AgentId>()?),
                None => None,
            };
            let filter = if import { Some(scope) } else { None };
            let mut report = scan_host_agents(&paths, &mut config, &mut ledger, filter)?;
            if let Some(only) = scope {
                report.agents.retain(|s| s.agent == only);
                report.total_unmanaged = report
                    .agents
                    .iter()
                    .map(|s| s.unmanaged_skills.len() + s.unmanaged_mcps.len())
                    .sum();
                report.total_drifted_skills =
                    report.agents.iter().map(|s| s.drifted_skills.len()).sum();
                report.total_drifted_mcps =
                    report.agents.iter().map(|s| s.drifted_mcps.len()).sum();
                report.total_parse_errors = report
                    .agents
                    .iter()
                    .filter(|s| s.parse_error.is_some())
                    .count();
            }
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_scan_report(&paths, &report, verbose);
            }
        }
        Commands::Auto {
            dry_run,
            distribute,
            agent,
            on_conflict,
            include_disabled,
        } => {
            let conflict_strategy = on_conflict.parse::<ConflictStrategy>()?;
            let scope = parse_agent_scope(&agent, &paths, &config, &ledger)?;
            let mut opts = if distribute {
                AutoConfigureOptions::distribute()
            } else {
                AutoConfigureOptions::quick_sync()
            };
            opts.scope = scope;
            opts.conflict_strategy = conflict_strategy;
            opts.include_disabled_mcps = include_disabled;
            opts.dry_run = dry_run;

            let report = execute_auto_configure(&paths, &mut config, &mut ledger, &opts)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_auto_configure_report(&report);
            }
        }
        Commands::Skill { action } => match action {
            SkillCommands::List {
                all,
                external,
                drifted,
            } => {
                if drifted {
                    let drift = detect_skill_drift(
                        &paths,
                        &config.skills,
                        &config.skill_sources,
                        &ledger.skill_mounts,
                        &ledger.managed_skills,
                    );
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&drift)?);
                    } else if drift.drifted_count == 0 {
                        println!(
                            "全部已纳管技能挂载状态正常（已同步 {} 项，通用继承 {} 项）。",
                            drift.synced_count, drift.inherited_count
                        );
                    } else {
                        for item in drift.drifted_items() {
                            println!(
                                "! {:<22} [{:<14}] {:?} — {}",
                                item.skill_id,
                                item.target.ledger_key(),
                                item.status,
                                item.detail
                            );
                        }
                    }
                } else if all || external {
                    let snapshot =
                        build_skill_catalog(&paths, &config.skills, &config.skill_sources);
                    let items: Vec<_> = snapshot
                        .skills
                        .iter()
                        .filter(|s| !external || !s.is_managed)
                        .collect();
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&items)?);
                    } else if items.is_empty() {
                        println!("未发现符合条件的技能条目。");
                    } else {
                        for item in items {
                            let badge = if item.is_managed {
                                "managed"
                            } else {
                                "external"
                            };
                            let targets = format_skill_targets(item.universal, &item.agents);
                            println!(
                                "• {:<24} ({:<8}) [{}] — {}",
                                item.id, badge, targets, item.summary
                            );
                        }
                    }
                } else {
                    let items: Vec<_> = config
                        .skills
                        .iter()
                        .map(|(id, entry)| {
                            inspect_skill_detailed(&paths, id, entry, &config.skill_sources)
                                .inspection
                        })
                        .collect();
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&items)?);
                    } else if items.is_empty() {
                        println!(
                            "当前尚未纳管任何 Skill（可运行 `preen auto`、`preen skill list --external` 或 `preen skill import <dir-or-git-url>`）。"
                        );
                    } else {
                        for item in items {
                            let universal =
                                config.skills.get(&item.id).is_some_and(|e| e.universal);
                            let targets = format_skill_targets(universal, &item.agents);
                            let src_badge = item.source_kind;
                            println!(
                                "• {:<24} ({:<8}) [{}] — {}",
                                item.id, src_badge, targets, item.summary
                            );
                        }
                    }
                }
            }
            SkillCommands::Import {
                source,
                subpath,
                git_ref,
                git,
                id,
                tags,
                agent,
            } => {
                let expanded = expand_tilde(&source, &paths.home_dir);
                let is_git_source = git
                    || subpath.is_some()
                    || git_ref.is_some()
                    || source.starts_with("https://")
                    || source.starts_with("http://")
                    || source.starts_with("git@")
                    || source.starts_with("file://")
                    || (!expanded.exists() && source.contains('/'));

                let (skill_id, entry) = if is_git_source {
                    import_git_skill(
                        &paths,
                        &source,
                        subpath.as_deref(),
                        git_ref.as_deref(),
                        id.as_deref(),
                        tags,
                    )?
                } else {
                    import_local_skill_dir(&paths, &expanded, id.as_deref(), tags)?
                };
                let target_csv_opt = agent.clone();
                let (_, fresh_cfg, fresh_ledger) =
                    with_locked_registry_and_ledger(&paths, |cfg, led| {
                        cfg.skills.insert(skill_id.clone(), entry);
                        if let Some(ref target_csv) = target_csv_opt {
                            apply_skill_target_csv(&paths, cfg, led, &skill_id, target_csv, true)?;
                        }
                        Ok(())
                    })?;
                config = fresh_cfg;
                ledger = fresh_ledger;
                let _ = &ledger;
                emit_status(
                    as_json,
                    "imported",
                    &skill_id,
                    &config.skills[&skill_id].agents,
                )?;
            }
            SkillCommands::Adopt {
                target,
                copy,
                id,
                agent,
            } => {
                let expanded = expand_tilde(&target, &paths.home_dir);
                let (source_dir, explicit_id) = if expanded.is_dir() {
                    (expanded, id.as_deref())
                } else {
                    let catalog =
                        build_skill_catalog(&paths, &config.skills, &config.skill_sources);
                    let found = catalog
                        .skills
                        .into_iter()
                        .find(|s| s.id == target && !s.is_managed)
                        .with_context(|| {
                            format!(
                                "未找到外部未纳管技能 `{target}`（请传入有效目录路径或先运行 `preen skill list --external` 查看）"
                            )
                        })?;
                    (
                        found.authoritative_dir,
                        id.as_deref().or(Some(target.as_str())),
                    )
                };
                let mode = if copy {
                    AdoptMode::CopyToStore
                } else {
                    AdoptMode::LinkInPlace
                };
                let mut adopted = adopt_external_skill(
                    &paths,
                    &mut config.skills,
                    &config.skill_sources,
                    &mut ledger.skill_mounts,
                    &mut ledger.managed_skills,
                    config.settings.mount_policy,
                    &source_dir,
                    explicit_id,
                    mode,
                    None,
                )?;
                ledger.save(&paths)?;
                config.save(&paths)?;
                if let Some(target_csv) = agent {
                    apply_skill_target_csv(
                        &paths,
                        &mut config,
                        &mut ledger,
                        &adopted.skill_id,
                        &target_csv,
                        true,
                    )?;
                    if let Some(updated_entry) = config.skills.get(&adopted.skill_id).cloned() {
                        adopted.entry = updated_entry;
                        let mut targets = Vec::new();
                        if adopted.entry.universal {
                            targets.push(SkillTarget::Universal);
                        }
                        for &a in &adopted.entry.agents {
                            targets.push(SkillTarget::Agent(a));
                        }
                        adopted.adopted_targets = targets;
                    }
                }
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&adopted)?);
                } else {
                    let mode_label = if copy { "复制入库" } else { "原位链接" };
                    println!(
                        "已完成技能纳管（{mode_label}）：`{}`（目标：{}）",
                        adopted.skill_id,
                        format_skill_targets(adopted.entry.universal, &adopted.entry.agents)
                    );
                }
            }
            SkillCommands::Sync { skill, dry_run } => {
                let mut allowed_targets =
                    std::collections::BTreeSet::from([SkillTarget::Universal]);
                for agent in AgentId::ALL {
                    if adapter_for(agent).is_detected(&paths) {
                        allowed_targets.insert(SkillTarget::Agent(agent));
                    }
                }
                let report = reconcile_skill_drift_scoped(
                    &paths,
                    &config.skills,
                    &config.skill_sources,
                    &mut ledger.skill_mounts,
                    &mut ledger.managed_skills,
                    config.settings.mount_policy,
                    skill.as_deref(),
                    Some(&allowed_targets),
                    dry_run,
                )?;
                if !dry_run && report.applied_count > 0 {
                    ledger.save(&paths)?;
                }
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else if report.actions.is_empty() {
                    println!("所有技能挂载均已同步，无需修复。");
                } else {
                    let prefix = if dry_run { "[dry-run]" } else { "✓" };
                    for act in &report.actions {
                        println!(
                            "{prefix} {} [{}] ({:?} -> {}) {}",
                            act.skill_id,
                            act.target.ledger_key(),
                            act.previous_status,
                            act.action,
                            act.error.as_deref().unwrap_or("")
                        );
                    }
                    println!(
                        "共 {} 项操作（已执行 {}，跳过 {}，失败 {}）。",
                        report.actions.len(),
                        report.applied_count,
                        report.skipped_count,
                        report.error_count
                    );
                }
            }
            SkillCommands::Update { name, all } => {
                let target_ids: Vec<String> = if all {
                    config
                        .skills
                        .iter()
                        .filter(|(_, e)| e.source.is_git())
                        .map(|(k, _)| k.clone())
                        .collect()
                } else if let Some(single) = name {
                    vec![single]
                } else {
                    bail!("请指定要更新的 Git Skill 名称，或传入 `--all` 更新全部远程技能");
                };

                let mut results = Vec::new();
                for skill_id in target_ids {
                    let sha =
                        update_managed_git_skill(&paths, &mut config, &mut ledger, &skill_id)?;
                    results.push(json!({
                        "id": skill_id,
                        "updated": sha.is_some(),
                        "commit": sha,
                    }));
                    if !as_json {
                        match results.last().and_then(|v| v["commit"].as_str()) {
                            Some(commit) => {
                                println!("✓ `{skill_id}` 已更新至最新提交 {commit}");
                            }
                            None => {
                                println!("• `{skill_id}` 当前已是上游最新版本");
                            }
                        }
                    }
                }
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&results)?);
                } else if results.is_empty() {
                    println!("当前没有已登记的 Git 远程源 Skill。");
                }
            }
            SkillCommands::Show { name } => {
                if let Some(entry) = config.skills.get(&name) {
                    let detail =
                        inspect_skill_detailed(&paths, &name, entry, &config.skill_sources);
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&detail)?);
                    } else {
                        println!(
                            "Skill: {} ({})",
                            detail.inspection.name, detail.inspection.id
                        );
                        println!("Summary: {}", detail.inspection.summary);
                        println!(
                            "Targets: {}",
                            format_skill_targets(detail.universal, &detail.inspection.agents)
                        );
                        println!(
                            "Path: {}",
                            paths.shorten_home(&detail.inspection.resolved_dir)
                        );
                        if !detail.inspection.ancillary_files.is_empty() {
                            println!(
                                "Files ({}): {}",
                                detail.inspection.ancillary_files.len(),
                                detail.inspection.ancillary_files.join(", ")
                            );
                        }
                        println!("\n{}", detail.inspection.markdown_body.trim());
                    }
                } else {
                    let catalog =
                        build_skill_catalog(&paths, &config.skills, &config.skill_sources);
                    let ext = catalog
                        .skills
                        .into_iter()
                        .find(|s| s.id == name)
                        .with_context(|| format!("未找到技能 `{name}`"))?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&ext)?);
                    } else {
                        println!("Skill (unmanaged): {} ({})", ext.name, ext.id);
                        println!("Summary: {}", ext.summary);
                        println!("Path: {}", paths.shorten_home(&ext.authoritative_dir));
                        println!("\n{}", ext.markdown_body.trim());
                    }
                }
            }
            SkillCommands::New {
                id,
                description,
                tags,
                body,
                stdin,
                agent,
            } => {
                if body.is_some() && stdin {
                    bail!("`--body` 与 `--stdin` 不能同时指定");
                }
                let resolved_body = if stdin {
                    let mut buf = String::new();
                    io::stdin()
                        .read_to_string(&mut buf)
                        .context("从标准输入读取 SKILL.md 正文失败")?;
                    buf
                } else {
                    body.unwrap_or_default()
                };
                let (skill_id, entry) =
                    create_new_skill(&paths, &id, &description, &resolved_body, tags)?;
                config.skills.insert(skill_id.clone(), entry);
                config.save(&paths)?;
                if let Some(target_csv) = agent {
                    apply_skill_target_csv(
                        &paths,
                        &mut config,
                        &mut ledger,
                        &skill_id,
                        &target_csv,
                        true,
                    )?;
                }
                let final_entry = &config.skills[&skill_id];
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "status": "created",
                            "id": skill_id,
                            "universal": final_entry.universal,
                            "agents": final_entry.agents,
                        }))?
                    );
                } else {
                    emit_status(false, "created", &skill_id, &final_entry.agents)?;
                }
            }
            SkillCommands::Enable { name, agent } => {
                apply_skill_target_csv(&paths, &mut config, &mut ledger, &name, &agent, true)?;
                emit_status(as_json, "enabled", &name, &config.skills[&name].agents)?;
            }
            SkillCommands::Disable { name, agent } => {
                apply_skill_target_csv(&paths, &mut config, &mut ledger, &name, &agent, false)?;
                emit_status(as_json, "disabled", &name, &config.skills[&name].agents)?;
            }
            SkillCommands::Remove { name, purge } => {
                delete_managed_skill(&paths, &mut config, &mut ledger, &name, purge)?;
                emit_status(as_json, "removed", &name, &BTreeSet::new())?;
            }
            SkillCommands::Consolidate { name, all } => {
                if all {
                    let rep =
                        consolidate_all_external_skills_to_store(&paths, &mut config, &mut ledger)?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&rep)?);
                    } else if rep.migrated_skills.is_empty() {
                        println!("所有已纳管技能均已位于标准目录 ~/.agents/skills 中，无需迁移。");
                    } else {
                        for sid in &rep.migrated_skills {
                            println!("✓ `{sid}` 已迁入标准目录 ~/.agents/skills/{sid}");
                        }
                        println!(
                            "共迁入 {} 项技能，跳过已在标准目录中的 {} 项。",
                            rep.migrated_skills.len(),
                            rep.skipped_already_in_store.len()
                        );
                    }
                } else if let Some(sid) = name {
                    let changed = consolidate_skill_to_standard_store(
                        &paths,
                        &mut config,
                        &mut ledger,
                        &sid,
                    )?;
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "id": sid,
                                "migrated": changed,
                                "store_dir": paths.skills_store_dir().join(&sid),
                            }))?
                        );
                    } else if changed {
                        println!(
                            "✓ `{sid}` 已迁入标准目录 ~/.agents/skills/{sid} 并重链已启用客户端"
                        );
                    } else {
                        println!("• `{sid}` 已经实体存储于标准目录 ~/.agents/skills/{sid}");
                    }
                } else {
                    bail!("请指定要迁入标准目录的技能 ID，或传入 `--all` 批量迁移全部外部链接技能");
                }
            }
            SkillCommands::InstallSelf { agent } => {
                let (md_path, mut enabled_agents) =
                    install_or_update_builtin_preen_skill(&paths, &mut config, &mut ledger, false)?;
                if let Some(target_csv) = agent {
                    apply_skill_target_csv(
                        &paths,
                        &mut config,
                        &mut ledger,
                        BUILTIN_PREEN_SKILL_ID,
                        &target_csv,
                        true,
                    )?;
                    if let Some(updated) = config.skills.get(BUILTIN_PREEN_SKILL_ID) {
                        enabled_agents = updated.agents.clone();
                    }
                }
                let universal = config
                    .skills
                    .get(BUILTIN_PREEN_SKILL_ID)
                    .map(|e| e.universal)
                    .unwrap_or(true);
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "status": "installed",
                            "id": BUILTIN_PREEN_SKILL_ID,
                            "path": md_path,
                            "universal": universal,
                            "agents": enabled_agents,
                        }))?
                    );
                } else {
                    println!(
                        "✓ 已安装/更新内置 Preen 官方技能：{}\n  生效范围：{}",
                        paths.shorten_home(&md_path),
                        format_skill_targets(universal, &enabled_agents)
                    );
                }
            }
            SkillCommands::Dir { action } => match action {
                SkillDirCommands::List => {
                    let builtins = builtin_skill_directories(&paths);
                    if as_json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "builtin": builtins,
                                "custom": config.skill_sources,
                            }))?
                        );
                    } else {
                        println!("内置主流技能目录：");
                        for d in &builtins {
                            let mark = if d.exists { "●" } else { "○" };
                            println!("  {mark} {:<26} {}", d.label, paths.shorten_home(&d.path));
                        }
                        println!("自定义外部技能源（{}）：", config.skill_sources.len());
                        if config.skill_sources.is_empty() {
                            println!("  （暂无，可通过 `preen skill dir add <path>` 添加）");
                        } else {
                            for src in &config.skill_sources {
                                let state = if src.enabled { "启用" } else { "停用" };
                                println!(
                                    "  • {:<18} [{}] ({:?}, rec={}, depth={}) — {}",
                                    src.id, state, src.kind, src.recursive, src.max_depth, src.path
                                );
                            }
                        }
                    }
                }
                SkillDirCommands::Add {
                    path,
                    label,
                    kind,
                    recursive,
                    max_depth,
                } => {
                    let dir_kind = match kind.trim().to_ascii_lowercase().as_str() {
                        "directory" | "dir" => SkillSourceDirKind::Directory,
                        "project" | "workspace" | "project_workspace" => {
                            SkillSourceDirKind::ProjectWorkspace
                        }
                        other => bail!("不支持的目录类型 `{other}`（可选：directory, project）"),
                    };
                    let added = config.add_skill_source(
                        &paths,
                        &path,
                        label.as_deref(),
                        dir_kind,
                        recursive,
                        max_depth,
                    )?;
                    config.save(&paths)?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&added)?);
                    } else {
                        println!(
                            "已添加技能源 `{}` ({}) -> {}",
                            added.id, added.label, added.path
                        );
                    }
                }
                SkillDirCommands::Remove { id } => {
                    let removed = config.remove_skill_source(&id)?;
                    config.save(&paths)?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&removed)?);
                    } else {
                        println!("已移除自定义技能源 `{}`。", removed.id);
                    }
                }
                SkillDirCommands::Enable { id } => {
                    let updated = config.set_skill_source_enabled(&id, true)?;
                    config.save(&paths)?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&updated)?);
                    } else {
                        println!("已启用技能源 `{}`。", updated.id);
                    }
                }
                SkillDirCommands::Disable { id } => {
                    let updated = config.set_skill_source_enabled(&id, false)?;
                    config.save(&paths)?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&updated)?);
                    } else {
                        println!("已停用技能源 `{}`。", updated.id);
                    }
                }
            },
        },
        Commands::Mcp { action } => match action {
            McpCommands::List { reveal } => {
                if as_json {
                    let masked_map: BTreeMap<String, McpServerEntry> = config
                        .mcp_servers
                        .iter()
                        .map(|(id, entry)| {
                            let mut clone = entry.clone();
                            clone.env = entry
                                .env
                                .iter()
                                .map(|(k, v)| {
                                    (k.clone(), crate::secret::mask_display_value(k, v, reveal))
                                })
                                .collect();
                            clone.headers = entry
                                .headers
                                .iter()
                                .map(|(k, v)| {
                                    (k.clone(), crate::secret::mask_display_value(k, v, reveal))
                                })
                                .collect();
                            (id.clone(), clone)
                        })
                        .collect();
                    println!("{}", serde_json::to_string_pretty(&masked_map)?);
                } else if config.mcp_servers.is_empty() {
                    println!(
                        "当前尚未纳管任何 MCP 服务（可运行 `preen auto` 或 `preen mcp add`）。"
                    );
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
            McpCommands::Show { name, reveal } => {
                let entry = config
                    .mcp_servers
                    .get(&name)
                    .with_context(|| format!("未找到已纳管的 MCP 服务 `{name}`"))?;
                let masked_env: BTreeMap<String, String> = entry
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), crate::secret::mask_display_value(k, v, reveal)))
                    .collect();
                let masked_headers: BTreeMap<String, String> = entry
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), crate::secret::mask_display_value(k, v, reveal)))
                    .collect();
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "name": name,
                            "transport": entry.transport,
                            "command": entry.command,
                            "args": entry.args,
                            "url": entry.url,
                            "env": masked_env,
                            "headers": masked_headers,
                            "agents": entry.agents,
                            "description": entry.description,
                        }))?
                    );
                } else {
                    println!("MCP: {name} ({})", entry.transport.as_str());
                    println!("Endpoint: {}", entry.endpoint_summary());
                    println!("Agents: {}", format_agents(&entry.agents));
                    if !masked_env.is_empty() {
                        println!("Env: {masked_env:?}");
                    }
                    if !masked_headers.is_empty() {
                        println!("Headers: {masked_headers:?}");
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
                    Some(csv) => resolve_mcp_target_agents(&csv, &paths, &config, &ledger)?,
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
                emit_status(
                    as_json,
                    "upserted",
                    &name,
                    &config.mcp_servers[&name].agents,
                )?;
            }
            McpCommands::Enable { name, agent } => {
                let targets = resolve_mcp_target_agents(&agent, &paths, &config, &ledger)?;
                set_mcp_agents_enabled(&paths, &mut config, &mut ledger, &name, &targets, true)?;
                emit_status(as_json, "enabled", &name, &config.mcp_servers[&name].agents)?;
            }
            McpCommands::Disable { name, agent } => {
                let targets = resolve_mcp_target_agents(&agent, &paths, &config, &ledger)?;
                set_mcp_agents_enabled(&paths, &mut config, &mut ledger, &name, &targets, false)?;
                emit_status(
                    as_json,
                    "disabled",
                    &name,
                    &config.mcp_servers[&name].agents,
                )?;
            }
            McpCommands::Remove { name } => {
                delete_managed_mcp(&paths, &mut config, &mut ledger, &name)?;
                emit_status(as_json, "removed", &name, &BTreeSet::new())?;
            }
        },
        Commands::Backup { action } => match action {
            BackupCommands::List => {
                let entries: Vec<_> = AgentId::ALL
                    .into_iter()
                    .filter_map(|agent| {
                        let adapter = adapter_for(agent);
                        let bak = adapter.latest_backup(&paths)?;
                        Some(json!({
                            "agent": agent,
                            "display_name": agent.display_name(),
                            "config_path": adapter.config_path(&paths),
                            "backup_path": bak.path,
                            "timestamp": bak.timestamp_label,
                            "size_bytes": bak.size_bytes,
                        }))
                    })
                    .collect();
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&entries)?);
                } else if entries.is_empty() {
                    println!("当前尚无宿主配置文件滚动备份快照。");
                } else {
                    for item in &entries {
                        println!(
                            "• {:<18} {} ({} B) — {}",
                            item["display_name"].as_str().unwrap_or(""),
                            item["timestamp"].as_str().unwrap_or(""),
                            item["size_bytes"].as_u64().unwrap_or(0),
                            item["backup_path"].as_str().unwrap_or(""),
                        );
                    }
                }
            }
            BackupCommands::Restore { agent } => {
                let agent_id = agent.parse::<AgentId>()?;
                let restored = adapter_for(agent_id).restore_backup(&paths)?;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "status": "restored",
                            "agent": agent_id,
                            "backup_path": restored,
                        }))?
                    );
                } else {
                    println!(
                        "已恢复 {} 的配置文件（来源快照：{}）。",
                        agent_id.display_name(),
                        restored.display()
                    );
                }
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

            let reports =
                crate::core::mcp_probe::probe_mcp_servers_concurrent(&paths, &targets, timeout);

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
            if reports.iter().any(|r| !r.ok) {
                return Err(SilentExitError(1).into());
            }
        }
        Commands::Agent { action } => {
            agent_cmd::run_agent_command(as_json, &paths, action)?;
        }
        Commands::Provider { action } => {
            flow_cmd::run_provider_command(as_json, &paths, &mut config, action)?;
        }
        Commands::Quota { action } => {
            flow_cmd::run_quota_command(as_json, &paths, &config, action)?;
        }
        Commands::Route { action } => {
            flow_cmd::run_route_command(as_json, &paths, &mut config, action)?;
        }
        Commands::Flow { action } => match *action {
            flow_cmd::FlowCommands::Enable { id, agent } => {
                flow_cmd::toggle_flow_clients_cli(
                    as_json,
                    &paths,
                    &mut config,
                    &mut ledger,
                    &id,
                    &agent,
                    true,
                )?;
            }
            flow_cmd::FlowCommands::Disable { id, agent } => {
                flow_cmd::toggle_flow_clients_cli(
                    as_json,
                    &paths,
                    &mut config,
                    &mut ledger,
                    &id,
                    &agent,
                    false,
                )?;
            }
            other => {
                flow_cmd::run_flow_command(as_json, &paths, &mut config, &mut ledger, other)?;
            }
        },
        Commands::Update { check, yes: _ } => {
            let updater = Updater::default();
            updater.check()?;
            let mut snap = updater.snapshot();
            let mut post_exit_installer_scheduled = false;
            if !check && snap.phase == UpdatePhase::Available && snap.supported {
                updater.install()?;
                post_exit_installer_scheduled = updater.apply_cli_post_install()?;
                snap = updater.snapshot();
            }
            if as_json {
                println!("{}", serde_json::to_string_pretty(&snap)?);
            } else {
                let lang = crate::i18n::Language::current();
                match lang {
                    crate::i18n::Language::ZhCn => {
                        println!(
                            "Preen 当前版本：v{}{}",
                            snap.current_version,
                            snap.target_version
                                .as_deref()
                                .map(|v| format!(" → 最新版本：v{v}"))
                                .unwrap_or_default()
                        );
                    }
                    crate::i18n::Language::EnUs => {
                        println!(
                            "Preen current version: v{}{}",
                            snap.current_version,
                            snap.target_version
                                .as_deref()
                                .map(|v| format!(" -> latest release: v{v}"))
                                .unwrap_or_default()
                        );
                    }
                }
                if let Some(msg) = &snap.message {
                    println!("{}", crate::i18n::localize_updater_message(msg, lang));
                }
                if snap.phase == UpdatePhase::ReadyToRestart {
                    if post_exit_installer_scheduled {
                        println!(
                            "{}",
                            lang.tr(
                                "新版本安装包已校验就绪，当前命令退出后将自动启动 Windows Installer 完成升级。",
                                "Verified MSI installer staged — Windows Installer will complete the upgrade automatically as this command exits.",
                            )
                        );
                    } else {
                        println!(
                            "{}",
                            lang.tr(
                                "新版本已安装完成，重新启动 Preen 即可生效。",
                                "Update installed — restart Preen to run the new version.",
                            )
                        );
                    }
                } else if snap.phase == UpdatePhase::Available && !snap.supported {
                    println!("{}: {RELEASES_PAGE}", lang.tr("发行页", "Releases"));
                }
            }
        }
    }
    Ok(())
}

fn parse_agent_scope(
    raw: &str,
    paths: &PreenPaths,
    config: &PreenConfig,
    ledger: &OwnershipLedger,
) -> Result<AgentScope> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("detected") {
        return Ok(AgentScope::DetectedOnly);
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return Ok(AgentScope::All);
    }
    let detected = inspect_host_agents(paths, config, ledger).detected_agent_set();
    let list = AgentId::parse_list_with_detected(trimmed, &detected)?;
    Ok(AgentScope::Selected(list.into_iter().collect()))
}

fn resolve_mcp_target_agents(
    csv: &str,
    paths: &PreenPaths,
    config: &PreenConfig,
    ledger: &OwnershipLedger,
) -> Result<BTreeSet<AgentId>> {
    let detected = inspect_host_agents(paths, config, ledger).detected_agent_set();
    let list = AgentId::parse_list_with_detected(csv, &detected)?;
    Ok(list.into_iter().collect())
}

fn apply_skill_target_csv(
    paths: &PreenPaths,
    config: &mut PreenConfig,
    ledger: &mut OwnershipLedger,
    skill_id: &str,
    csv: &str,
    enabled: bool,
) -> Result<()> {
    let detected = inspect_host_agents(paths, config, ledger).detected_agent_set();
    let mut enable_universal = false;
    let mut agent_tokens = Vec::new();
    for tok in csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if tok.eq_ignore_ascii_case("universal") || tok.eq_ignore_ascii_case("agents") {
            enable_universal = true;
        } else {
            agent_tokens.push(tok);
        }
    }

    if !enable_universal && agent_tokens.is_empty() {
        bail!("请至少指定一个目标（universal, detected, all 或具体客户端名）");
    }

    if enable_universal {
        set_skill_target_enabled(
            paths,
            &mut config.skills,
            &config.skill_sources,
            &mut ledger.skill_mounts,
            &mut ledger.managed_skills,
            config.settings.mount_policy,
            skill_id,
            SkillTarget::Universal,
            enabled,
        )?;
        ledger.save(paths)?;
        config.save(paths)?;
    }

    if !agent_tokens.is_empty() {
        let joined = agent_tokens.join(",");
        let list = AgentId::parse_list_with_detected(&joined, &detected)?;
        let targets: BTreeSet<AgentId> = list.into_iter().filter(|a| a.supports_skills()).collect();
        if !targets.is_empty() {
            set_skill_agents_enabled(paths, config, ledger, skill_id, &targets, enabled)?;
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

fn format_skill_targets(universal: bool, agents: &BTreeSet<AgentId>) -> String {
    let mut parts = Vec::new();
    if universal {
        parts.push("universal");
    }
    for a in agents {
        parts.push(a.short_alias());
    }
    if parts.is_empty() {
        "未启用".to_string()
    } else {
        parts.join(", ")
    }
}

fn emit_status(as_json: bool, status: &str, id: &str, agents: &BTreeSet<AgentId>) -> Result<()> {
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
        println!(
            "已完成 {status}: `{id}`（当前启用 Agent：{}）",
            format_agents(agents)
        );
    }
    Ok(())
}

fn print_scan_report(
    paths: &PreenPaths,
    report: &crate::core::apply::HostScanReport,
    verbose: bool,
) {
    if !report.imported_skills.is_empty() || !report.imported_mcps.is_empty() {
        println!(
            "已导入 Skills {} 项、MCP 服务 {} 项。",
            report.imported_skills.len(),
            report.imported_mcps.len()
        );
    }
    if !report.skipped_conflicts.is_empty() {
        println!(
            "⚠ 发现 {} 项配置冲突已安全跳过（可使用 `preen auto --dry-run` 查看详情）。",
            report.skipped_conflicts.len()
        );
    }
    for s in &report.agents {
        let state_str = match s.detection_status {
            DetectionStatus::Configured => "已配置",
            DetectionStatus::Installed => "已安装",
            DetectionStatus::NotFound => "未检出",
        };
        let drift_cnt = s.drifted_skills.len() + s.drifted_mcps.len();
        let drift_suffix = if drift_cnt > 0 {
            format!(" · 漂移: {drift_cnt}")
        } else {
            String::new()
        };
        let err_suffix = if s.parse_error.is_some() {
            " · ⚠ 解析异常"
        } else {
            ""
        };
        println!(
            "• {:<18} ({}) — 托管: {} Skills / {} MCP · 未纳管: {} Skills / {} MCP{}{} · {}",
            s.display_name,
            state_str,
            s.managed_skills.len(),
            s.managed_mcps.len(),
            s.unmanaged_skills.len(),
            s.unmanaged_mcps.len(),
            drift_suffix,
            err_suffix,
            paths.shorten_home(&s.config_path),
        );
        if verbose {
            if s.detected_hosts.len() > 1 {
                let hosts: Vec<_> = s
                    .detected_hosts
                    .iter()
                    .map(|p| paths.shorten_home(p))
                    .collect();
                println!("    多宿主配置：{}", hosts.join(", "));
            }
            if !s.disabled_mcps.is_empty() {
                println!("    宿主已禁用 MCP：{}", s.disabled_mcps.join(", "));
            }
            if let Some(err) = &s.parse_error {
                println!("    ⚠ 配置解析失败：{err}");
            }
            for d in &s.drifted_skills {
                println!(
                    "    ! 技能漂移 `{}` ({:?})：{}",
                    d.skill_id, d.status, d.detail
                );
            }
            for d in &s.drifted_mcps {
                println!(
                    "    ! MCP 漂移 `{}` ({:?})：{}",
                    d.server_id, d.kind, d.detail
                );
            }
        }
    }
}

fn print_auto_configure_report(report: &crate::core::model::AutoConfigureReport) {
    if report.dry_run {
        println!(
            "[dry-run] 计划执行 {} 项操作（涉及 {} 个客户端，{} 项冲突，{} 条提示）：",
            report.plan.actions.len(),
            report.plan.affected_agents.len(),
            report.skipped_conflicts.len(),
            report.warnings.len(),
        );
        for act in &report.plan.actions {
            let target_label = if act.universal_target {
                "Universal (~/.agents/skills)"
            } else {
                act.agent.display_name()
            };
            println!(
                "  • [{:?}] {:<20} ({}) — {}",
                act.kind, act.id, target_label, act.detail
            );
        }
    } else {
        println!(
            "自动配置完成：导入 Skills {} 项 / MCP {} 项 · 同步分发 Skills {} / MCP {} · 修复漂移 {} 项 · 创建备份 {} 份。",
            report.imported_skills.len(),
            report.imported_mcps.len(),
            report.synced_skills,
            report.synced_mcps,
            report.repaired_items,
            report.backups_created.len(),
        );
    }
    for c in &report.skipped_conflicts {
        let target_label = if c.universal_target {
            "Universal (~/.agents/skills)"
        } else {
            c.agent.display_name()
        };
        println!(
            "  ⚠ 冲突跳过 [{:?}] `{}` @ {}：{}（现有：{} / 传入：{}）",
            c.kind, c.id, target_label, c.reason, c.existing_summary, c.incoming_summary
        );
    }
    for w in &report.warnings {
        println!("  ℹ {w}");
    }
}
