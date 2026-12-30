//! Safe lifecycle execution engine for AI Agents: non-destructive Uninstall
//! and two-tier Symlink-Safe User Data Cleanup (`SafeSlim` vs `FullReset` with config backups).

use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Result, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::{
    core::agent_manager::{
        AgentDataCategory, AgentInstallChannel, AgentInventoryItem, ManagedAgentId,
        build_augmented_path_env, collect_candidate_bin_dirs, format_bytes, path_size_bounded,
    },
    platform::PreenPaths,
};

const MAX_CONFIG_BACKUP_BYTES: u64 = 2 * 1024 * 1024;
const SNAPSHOT_CONFIG_NAMES: &[&str] = &[
    "settings.json",
    "mcp.json",
    "mcp_config.json",
    "claude_desktop_config.json",
    "config.toml",
    "tui.toml",
    "opencode.json",
    "opencode.jsonc",
    "openclaw.json",
    ".claude.json",
    "config.yml",
    "models.json",
    "models.yml",
    ".aider.conf.yml",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum AgentCleanMode {
    /// Removes `CacheAndLogs` (and `HistoryAndSessions` if `include_sessions` is true), preserving
    /// authentication tokens, configuration files, `skills/` mounts, `RuntimePackages`, and
    /// `WorkspaceData`.
    SafeSlim { include_sessions: bool },
    /// Resets the agent's user configuration, credentials, caches, and sessions after snapshotting
    /// small config files into Preen's backup directory and safely unlinking any symlinked skills
    /// without recursing into symlink targets. Preserves `WorkspaceData` unless
    /// `include_workspaces` is true, and preserves `RuntimePackages` while the binary remains
    /// installed.
    FullReset { include_workspaces: bool },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentUninstallOptions {
    pub purge_user_data: bool,
    pub dry_run: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentActionOutcome {
    pub agent: ManagedAgentId,
    pub action: &'static str,
    pub dry_run: bool,
    pub ok: bool,
    pub summary_zh: String,
    pub summary_en: String,
    pub executed_commands: Vec<String>,
    pub output_log: String,
    pub freed_bytes: u64,
    pub affected_paths: Vec<PathBuf>,
}

#[derive(Clone, Debug)]
struct PlannedCommand {
    program: PathBuf,
    args: Vec<String>,
    display: String,
    hint_dir: Option<PathBuf>,
}

impl PlannedCommand {
    fn new(program: PathBuf, args: &[&str], hint_dir: Option<PathBuf>) -> Self {
        let display = if args.is_empty() {
            program.display().to_string()
        } else {
            format!("{} {}", program.display(), args.join(" "))
        };
        Self {
            program,
            args: args.iter().map(|s| (*s).to_string()).collect(),
            display,
            hint_dir,
        }
    }
}

fn locate_helper_tool(paths: &PreenPaths, tool: &str, hint_dir: Option<&Path>) -> PathBuf {
    let mut search_dirs = Vec::new();
    if let Some(h) = hint_dir {
        search_dirs.push(h.to_path_buf());
    }
    search_dirs.extend(collect_candidate_bin_dirs(paths));

    let names: Vec<String> = if cfg!(windows) {
        vec![
            format!("{tool}.exe"),
            format!("{tool}.cmd"),
            tool.to_string(),
        ]
    } else {
        vec![tool.to_string()]
    };

    for dir in search_dirs {
        for n in &names {
            let candidate = dir.join(n);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(tool)
}

fn execute_planned_command(paths: &PreenPaths, cmd: &PlannedCommand) -> (bool, String) {
    let augmented = build_augmented_path_env(paths, cmd.hint_dir.as_deref());
    let mut proc = Command::new(&cmd.program);
    crate::platform::configure_hidden_process(&mut proc);
    proc.args(&cmd.args).env("PATH", augmented);

    match crate::platform::run_command_with_timeout(
        proc,
        std::time::Duration::from_secs(180),
        &cmd.display,
    ) {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let mut log = String::new();
            if !stdout.trim().is_empty() {
                log.push_str(stdout.trim());
            }
            if !stderr.trim().is_empty() {
                if !log.is_empty() {
                    log.push('\n');
                }
                log.push_str(stderr.trim());
            }
            (out.status.success(), log)
        }
        Err(err) => (false, format!("{}: {err}", cmd.display)),
    }
}

/// Plans or executes uninstallation of an agent's binary/package, optionally purging user data.
pub fn plan_or_uninstall_agent(
    paths: &PreenPaths,
    item: &AgentInventoryItem,
    opts: AgentUninstallOptions,
) -> AgentActionOutcome {
    let name = item.id.display_name();
    let Some(primary) = item.primary_binary() else {
        if opts.purge_user_data {
            return plan_or_clean_agent_data(
                paths,
                item,
                AgentCleanMode::FullReset {
                    include_workspaces: false,
                },
                opts.dry_run,
            );
        }
        return AgentActionOutcome {
            agent: item.id,
            action: "uninstall",
            dry_run: opts.dry_run,
            ok: false,
            summary_zh: format!("未检出 {name} 可执行文件。如需清理残留目录，请使用数据清理功能。"),
            summary_en: format!(
                "No executable found for {name}. Use Clean User Data to remove residual folders."
            ),
            executed_commands: Vec::new(),
            output_log: String::new(),
            freed_bytes: 0,
            affected_paths: Vec::new(),
        };
    };

    if primary.channel == AgentInstallChannel::SystemApp {
        return AgentActionOutcome {
            agent: item.id,
            action: "uninstall",
            dry_run: opts.dry_run,
            ok: false,
            summary_zh: format!("{name} 属于桌面系统应用，请通过操作系统应用管理器卸载。"),
            summary_en: format!(
                "{name} is a desktop application; please uninstall it via your OS package/app manager."
            ),
            executed_commands: Vec::new(),
            output_log: String::new(),
            freed_bytes: 0,
            affected_paths: vec![primary.path.clone()],
        };
    }

    let hint_dir = primary.path.parent().map(Path::to_path_buf);
    let mut cmds: Vec<PlannedCommand> = Vec::new();
    let mut fs_removals: Vec<PathBuf> = Vec::new();

    // OpenClaw two-step teardown: remove Gateway daemon service before removing the CLI package.
    if item.id == ManagedAgentId::OpenClaw {
        let scope_args: &[&str] = if opts.purge_user_data && cfg!(target_os = "macos") {
            &[
                "uninstall",
                "--service",
                "--state",
                "--app",
                "--yes",
                "--non-interactive",
            ]
        } else if opts.purge_user_data {
            &[
                "uninstall",
                "--service",
                "--state",
                "--yes",
                "--non-interactive",
            ]
        } else {
            &["uninstall", "--service", "--yes", "--non-interactive"]
        };
        cmds.push(PlannedCommand::new(
            primary.path.clone(),
            scope_args,
            hint_dir.clone(),
        ));
    }

    match primary.channel {
        AgentInstallChannel::Bun => {
            if let Some(pkg) = item.id.npm_package() {
                let bun = locate_helper_tool(paths, "bun", hint_dir.as_deref());
                cmds.push(PlannedCommand::new(bun, &["remove", "-g", pkg], hint_dir));
            }
        }
        AgentInstallChannel::Npm => {
            if let Some(pkg) = item.id.npm_package() {
                let npm = locate_helper_tool(paths, "npm", hint_dir.as_deref());
                cmds.push(PlannedCommand::new(
                    npm,
                    &["uninstall", "-g", pkg],
                    hint_dir,
                ));
            }
        }
        AgentInstallChannel::Pnpm => {
            if let Some(pkg) = item.id.npm_package() {
                let pnpm = locate_helper_tool(paths, "pnpm", hint_dir.as_deref());
                cmds.push(PlannedCommand::new(pnpm, &["remove", "-g", pkg], hint_dir));
            }
        }
        AgentInstallChannel::Homebrew => {
            if let Some((formula, is_cask)) = item.id.brew_formula() {
                let brew = locate_helper_tool(paths, "brew", hint_dir.as_deref());
                if is_cask {
                    cmds.push(PlannedCommand::new(
                        brew,
                        &["uninstall", "--cask", formula],
                        hint_dir,
                    ));
                } else {
                    cmds.push(PlannedCommand::new(brew, &["uninstall", formula], hint_dir));
                }
            }
        }
        AgentInstallChannel::Scoop => {
            if let Some(pkg) = item.id.scoop_package() {
                let scoop = locate_helper_tool(paths, "scoop", hint_dir.as_deref());
                cmds.push(PlannedCommand::new(scoop, &["uninstall", pkg], hint_dir));
            }
        }
        AgentInstallChannel::Winget => {
            if let Some(id) = item.id.winget_id() {
                let winget = locate_helper_tool(paths, "winget", hint_dir.as_deref());
                cmds.push(PlannedCommand::new(
                    winget,
                    &["uninstall", "--id", id, "-e"],
                    hint_dir,
                ));
            }
        }
        AgentInstallChannel::Uv => {
            if let Some(pkg) = item.id.pypi_package() {
                let uv = locate_helper_tool(paths, "uv", hint_dir.as_deref());
                cmds.push(PlannedCommand::new(
                    uv,
                    &["tool", "uninstall", pkg],
                    hint_dir,
                ));
            }
        }
        AgentInstallChannel::Pipx => {
            if let Some(pkg) = item.id.pypi_package() {
                let pipx = locate_helper_tool(paths, "pipx", hint_dir.as_deref());
                cmds.push(PlannedCommand::new(pipx, &["uninstall", pkg], hint_dir));
            }
        }
        AgentInstallChannel::NativeStandalone | AgentInstallChannel::Unknown => {
            if primary.path.starts_with(&paths.home_dir) {
                fs_removals.push(primary.path.clone());
                match item.id {
                    ManagedAgentId::ClaudeCode => {
                        let share = paths.home_dir.join(".local/share/claude");
                        if share.exists() {
                            fs_removals.push(share);
                        }
                    }
                    ManagedAgentId::Codex => {
                        let pkgs = paths.home_dir.join(".codex/packages");
                        if pkgs.exists() {
                            fs_removals.push(pkgs);
                        }
                        let win_codex = paths.home_dir.join("AppData/Local/Programs/OpenAI/Codex");
                        if win_codex.exists() {
                            fs_removals.push(win_codex);
                        }
                    }
                    ManagedAgentId::Omp => {
                        let lock = paths.home_dir.join(".local/bin/omp.lock");
                        if lock.exists() {
                            fs_removals.push(lock);
                        }
                        let win_omp = paths.home_dir.join("AppData/Local/omp");
                        if win_omp.exists() {
                            fs_removals.push(win_omp);
                        }
                    }
                    ManagedAgentId::OpenCode => {
                        let oc_dir = paths.home_dir.join(".opencode");
                        if oc_dir.exists() {
                            fs_removals.push(oc_dir);
                        }
                    }
                    _ => {}
                }
            }
        }
        AgentInstallChannel::Cargo | AgentInstallChannel::SystemApp => {}
    }

    if cmds.is_empty() && fs_removals.is_empty() {
        return AgentActionOutcome {
            agent: item.id,
            action: "uninstall",
            dry_run: opts.dry_run,
            ok: false,
            summary_zh: format!("未能为 {name} 的当前安装位置生成安全卸载指令。"),
            summary_en: format!("Could not determine a safe uninstall procedure for {name}."),
            executed_commands: Vec::new(),
            output_log: String::new(),
            freed_bytes: 0,
            affected_paths: Vec::new(),
        };
    }

    let mut executed_commands: Vec<String> = cmds.iter().map(|c| c.display.clone()).collect();
    let mut logs: Vec<String> = Vec::new();
    let mut affected_paths = fs_removals.clone();
    let mut freed_bytes = 0u64;
    let mut ok = true;

    if opts.dry_run {
        for p in &fs_removals {
            freed_bytes = freed_bytes.saturating_add(path_size_bounded(p));
        }
        if opts.purge_user_data {
            let clean_plan = plan_or_clean_agent_data(
                paths,
                item,
                AgentCleanMode::FullReset {
                    include_workspaces: false,
                },
                true,
            );
            freed_bytes = freed_bytes.saturating_add(clean_plan.freed_bytes);
            affected_paths.extend(clean_plan.affected_paths);
        }
        return AgentActionOutcome {
            agent: item.id,
            action: "uninstall",
            dry_run: true,
            ok: true,
            summary_zh: format!("将卸载 {name}（预计释放 {}）", format_bytes(freed_bytes)),
            summary_en: format!(
                "Will uninstall {name} (reclaiming ~{})",
                format_bytes(freed_bytes)
            ),
            executed_commands,
            output_log: String::new(),
            freed_bytes,
            affected_paths,
        };
    }

    for cmd in &cmds {
        let (step_ok, out) = execute_planned_command(paths, cmd);
        if !out.is_empty() {
            logs.push(format!("$ {}\n{out}", cmd.display));
        }
        // For OpenClaw service teardown, non-zero can simply mean service wasn't installed;
        // only fail hard if it's the primary package uninstall command.
        if !step_ok
            && !(item.id == ManagedAgentId::OpenClaw
                && cmd.args.first().map(String::as_str) == Some("uninstall"))
        {
            ok = false;
        }
    }

    for target in &fs_removals {
        if fs::symlink_metadata(target).is_ok() {
            match safe_delete_path_within_home(&paths.home_dir, target) {
                Ok(bytes) => {
                    freed_bytes = freed_bytes.saturating_add(bytes);
                    executed_commands.push(format!("rm {}", paths.shorten_home(target)));
                }
                Err(err) => {
                    ok = false;
                    logs.push(format!("移除 {} 失败: {err}", target.display()));
                }
            }
        }
    }

    if ok && opts.purge_user_data {
        let clean_res = plan_or_clean_agent_data(
            paths,
            item,
            AgentCleanMode::FullReset {
                include_workspaces: false,
            },
            false,
        );
        freed_bytes = freed_bytes.saturating_add(clean_res.freed_bytes);
        affected_paths.extend(clean_res.affected_paths);
        if !clean_res.output_log.is_empty() {
            logs.push(clean_res.output_log);
        }
        if !clean_res.ok {
            ok = false;
        }
    }

    AgentActionOutcome {
        agent: item.id,
        action: "uninstall",
        dry_run: false,
        ok,
        summary_zh: if ok {
            if opts.purge_user_data {
                format!(
                    "已卸载 {name} 并清理用户数据（释放 {}）",
                    format_bytes(freed_bytes)
                )
            } else {
                format!("已卸载 {name} 可执行程序（保留用户配置目录）")
            }
        } else {
            format!("卸载 {name} 过程中出现错误，请查看日志")
        },
        summary_en: if ok {
            if opts.purge_user_data {
                format!(
                    "Uninstalled {name} and purged user data (freed {})",
                    format_bytes(freed_bytes)
                )
            } else {
                format!("Uninstalled {name} executable (user data preserved)")
            }
        } else {
            format!("Errors occurred while uninstalling {name}; check output log")
        },
        executed_commands,
        output_log: logs.join("\n\n"),
        freed_bytes,
        affected_paths,
    }
}

/// Plans or executes user-data cleanup for an agent (`SafeSlim` or `FullReset`).
pub fn plan_or_clean_agent_data(
    paths: &PreenPaths,
    item: &AgentInventoryItem,
    mode: AgentCleanMode,
    dry_run: bool,
) -> AgentActionOutcome {
    let name = item.id.display_name();
    let targets = collect_clean_targets(paths, item, mode);

    if targets.is_empty() {
        return AgentActionOutcome {
            agent: item.id,
            action: "clean",
            dry_run,
            ok: true,
            summary_zh: format!("{name} 当前没有可清理的数据项。"),
            summary_en: format!("No cleanable user data found for {name}."),
            executed_commands: Vec::new(),
            output_log: String::new(),
            freed_bytes: 0,
            affected_paths: Vec::new(),
        };
    }

    if dry_run {
        let est: u64 = targets.iter().map(|p| path_size_bounded(p)).sum();
        return AgentActionOutcome {
            agent: item.id,
            action: "clean",
            dry_run: true,
            ok: true,
            summary_zh: format!(
                "预计清理 {} 项路径，释放约 {}",
                targets.len(),
                format_bytes(est)
            ),
            summary_en: format!(
                "Will clean {} path(s), reclaiming ~{}",
                targets.len(),
                format_bytes(est)
            ),
            executed_commands: Vec::new(),
            output_log: targets
                .iter()
                .map(|p| paths.shorten_home(p))
                .collect::<Vec<_>>()
                .join("\n"),
            freed_bytes: est,
            affected_paths: targets,
        };
    }

    let mut logs = Vec::new();
    if matches!(mode, AgentCleanMode::FullReset { .. })
        && let Ok(Some(backup_dir)) = snapshot_agent_configs_before_reset(paths, item)
    {
        logs.push(format!(
            "备份关键配置文件至 / Backed up config files to: {}",
            paths.shorten_home(&backup_dir)
        ));
    }

    let mut freed_bytes = 0u64;
    let mut removed_paths = Vec::new();
    let mut ok = true;

    for target in targets {
        if fs::symlink_metadata(&target).is_err() {
            continue;
        }
        match safe_delete_path_within_home(&paths.home_dir, &target) {
            Ok(bytes) => {
                freed_bytes = freed_bytes.saturating_add(bytes);
                logs.push(format!(
                    "已清理 / Cleaned: {} ({})",
                    paths.shorten_home(&target),
                    format_bytes(bytes)
                ));
                removed_paths.push(target);
            }
            Err(err) => {
                ok = false;
                logs.push(format!("清理失败 / Failed {}: {err}", target.display()));
            }
        }
    }

    // If resetting Gemini CLI emptied `~/.gemini` completely (no Antigravity siblings inside),
    // tidy up the empty `~/.gemini` parent folder harmlessly.
    if item.id == ManagedAgentId::GeminiCli && matches!(mode, AgentCleanMode::FullReset { .. }) {
        let gemini_dir = paths.home_dir.join(".gemini");
        if gemini_dir.is_dir() {
            let _ = fs::remove_dir(&gemini_dir);
        }
    }

    AgentActionOutcome {
        agent: item.id,
        action: "clean",
        dry_run: false,
        ok,
        summary_zh: if ok {
            format!(
                "已清理 {name} 的 {} 项数据，释放 {}",
                removed_paths.len(),
                format_bytes(freed_bytes)
            )
        } else {
            format!(
                "{name} 部分目录清理失败，已释放 {}",
                format_bytes(freed_bytes)
            )
        },
        summary_en: if ok {
            format!(
                "Cleaned {} item(s) for {name}, freed {}",
                removed_paths.len(),
                format_bytes(freed_bytes)
            )
        } else {
            format!(
                "Partial cleanup errors for {name}; freed {}",
                format_bytes(freed_bytes)
            )
        },
        executed_commands: Vec::new(),
        output_log: logs.join("\n"),
        freed_bytes,
        affected_paths: removed_paths,
    }
}

fn kimi_custom_home_dir(paths: &PreenPaths) -> Option<PathBuf> {
    let default_root = paths.home_dir.join(".kimi-code");
    paths
        .env_override("KIMI_CODE_HOME")
        .map(PathBuf::from)
        .filter(|p| p != &default_root)
}

fn collect_clean_targets(
    paths: &PreenPaths,
    item: &AgentInventoryItem,
    mode: AgentCleanMode,
) -> Vec<PathBuf> {
    let custom_home = (item.id == ManagedAgentId::KimiCli)
        .then(|| kimi_custom_home_dir(paths))
        .flatten();
    collect_clean_targets_with_kimi_home(paths, item, mode, custom_home.as_deref())
}

fn collect_clean_targets_with_kimi_home(
    paths: &PreenPaths,
    item: &AgentInventoryItem,
    mode: AgentCleanMode,
    kimi_custom_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut targets = Vec::new();

    match mode {
        AgentCleanMode::SafeSlim { include_sessions } => {
            for dp in &item.data_paths {
                if !dp.exists || !dp.direct_cleanable {
                    continue;
                }
                let should_clean = match dp.category {
                    AgentDataCategory::CacheAndLogs => true,
                    AgentDataCategory::HistoryAndSessions => include_sessions,
                    AgentDataCategory::ConfigAndAuth
                    | AgentDataCategory::RuntimePackages
                    | AgentDataCategory::WorkspaceData => false,
                };
                if should_clean && dp.path.starts_with(&paths.home_dir) {
                    targets.push(dp.path.clone());
                }
            }
        }
        AgentCleanMode::FullReset { include_workspaces } => {
            // Protect general-purpose desktop editors (`VS Code`, `Cursor`, `Windsurf`, `Zed`)
            // from having their entire non-AI editor profile (`User/settings.json`, keybindings,
            // snippets, workspaces) wiped out! For shared desktop IDEs, only reset AI dot-dirs
            // (`~/.copilot`, `~/.cursor`, `~/.codeium/windsurf`) plus `CacheAndLogs` &
            // `HistoryAndSessions` (while `detach_agent_bindings` cleans managed MCP keys).
            if matches!(
                item.id,
                ManagedAgentId::VsCode
                    | ManagedAgentId::Cursor
                    | ManagedAgentId::Windsurf
                    | ManagedAgentId::Zed
            ) {
                for dp in &item.data_paths {
                    if !dp.exists || !dp.direct_cleanable || !dp.path.starts_with(&paths.home_dir) {
                        continue;
                    }
                    let is_ai_dot_dir = dp.path == paths.home_dir.join(".copilot")
                        || dp.path == paths.home_dir.join(".cursor")
                        || dp.path == paths.home_dir.join(".codeium").join("windsurf");
                    let should_clean = is_ai_dot_dir
                        || matches!(
                            dp.category,
                            AgentDataCategory::CacheAndLogs | AgentDataCategory::HistoryAndSessions
                        );
                    if should_clean {
                        targets.push(dp.path.clone());
                    }
                }
            } else {
                // Collect protected paths (`WorkspaceData` when `!include_workspaces`, and
                // `RuntimePackages` so resetting user config doesn't break a standalone binary).
                let protected: Vec<PathBuf> = item
                    .data_paths
                    .iter()
                    .filter(|dp| {
                        dp.exists
                            && match dp.category {
                                AgentDataCategory::RuntimePackages => true,
                                AgentDataCategory::WorkspaceData => !include_workspaces,
                                _ => false,
                            }
                    })
                    .map(|dp| dp.path.clone())
                    .collect();

                for root in &item.root_data_dirs {
                    if fs::symlink_metadata(root).is_err() || !root.starts_with(&paths.home_dir) {
                        continue;
                    }
                    if protected.iter().any(|p| p == root) {
                        continue;
                    }
                    // If any protected path lives inside `root`, delete non-protected children
                    // individually instead of nuking `root` wholesale.
                    let has_nested_protected = protected.iter().any(|p| p.starts_with(root));
                    if has_nested_protected {
                        if let Ok(rd) = fs::read_dir(root) {
                            for entry in rd.flatten() {
                                let child = entry.path();
                                let child_is_protected = protected
                                    .iter()
                                    .any(|prot| prot == &child || prot.starts_with(&child));
                                if !child_is_protected {
                                    targets.push(child);
                                }
                            }
                        }
                    } else {
                        targets.push(root.clone());
                    }
                }
            }
        }
    }

    // Defense in depth: when KIMI_CODE_HOME is customized, never delete that directory
    // wholesale or any ancestor directory containing it. Also refuse targets inside a
    // symlinked custom home or when custom home aliases `paths.home_dir`.
    if item.id == ManagedAgentId::KimiCli
        && let Some(custom) = kimi_custom_home
    {
        let custom_is_unsafe = custom == paths.home_dir
            || fs::symlink_metadata(custom).is_ok_and(|m| crate::platform::is_link_or_junction(&m))
            || (custom.exists()
                && paths.home_dir.exists()
                && fs::canonicalize(custom).ok() == fs::canonicalize(&paths.home_dir).ok());
        targets.retain(|t| {
            t != custom && !custom.starts_with(t) && !(custom_is_unsafe && t.starts_with(custom))
        });
    }

    targets.sort();
    targets.dedup();
    targets
}

fn snapshot_agent_configs_before_reset(
    paths: &PreenPaths,
    item: &AgentInventoryItem,
) -> Result<Option<PathBuf>> {
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let dest_root = paths
        .data_dir
        .join("backups")
        .join("agent-reset")
        .join(item.id.as_str())
        .join(stamp);
    let mut copied_any = false;

    for root in &item.root_data_dirs {
        let Ok(meta) = fs::symlink_metadata(root) else {
            continue;
        };
        if crate::platform::is_link_or_junction(&meta) {
            continue;
        }
        if meta.is_file() {
            if meta.len() <= MAX_CONFIG_BACKUP_BYTES
                && let Some(fname) = root.file_name()
            {
                fs::create_dir_all(&dest_root)?;
                let _ = fs::copy(root, dest_root.join(fname));
                copied_any = true;
            }
            continue;
        }
        if meta.is_dir() {
            for &cfg_name in SNAPSHOT_CONFIG_NAMES {
                for candidate in [
                    root.join(cfg_name),
                    root.join("agent").join(cfg_name),
                    root.join("User").join(cfg_name),
                    root.join("settings").join(cfg_name),
                ] {
                    if let Ok(cmeta) = fs::symlink_metadata(&candidate)
                        && cmeta.is_file()
                        && cmeta.len() <= MAX_CONFIG_BACKUP_BYTES
                    {
                        fs::create_dir_all(&dest_root)?;
                        let flat_name = candidate
                            .strip_prefix(root)
                            .unwrap_or(&candidate)
                            .to_string_lossy()
                            .replace(['/', '\\'], "__");
                        let _ = fs::copy(&candidate, dest_root.join(flat_name));
                        copied_any = true;
                    }
                }
            }
        }
    }

    Ok(copied_any.then_some(dest_root))
}

/// Deletes `target` strictly within `home_dir` while NEVER following symlinks (protecting Preen's
/// central `~/.config/preen/skills/*` store when unlinking symlinked agent skill directories).
pub fn safe_delete_path_within_home(home_dir: &Path, target: &Path) -> Result<u64> {
    if home_dir.as_os_str().is_empty() {
        bail!("home_dir cannot be empty");
    }
    if target
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!(
            "refusing to delete path containing `..`: {}",
            target.display()
        );
    }
    if !target.starts_with(home_dir) {
        bail!(
            "refusing to delete path outside user home: {}",
            target.display()
        );
    }

    let forbidden_roots = [
        home_dir.to_path_buf(),
        home_dir.join(".config"),
        home_dir.join(".config/preen"),
        home_dir.join(".config/systemd"),
        home_dir.join(".config/systemd/user"),
        home_dir.join(".local"),
        home_dir.join(".local/bin"),
        home_dir.join(".local/share"),
        home_dir.join(".local/share/preen"),
        home_dir.join(".local/state"),
        home_dir.join(".cache"),
        home_dir.join(".agents"),
        home_dir.join("scoop"),
        home_dir.join("scoop/shims"),
        home_dir.join("AppData"),
        home_dir.join("AppData/Roaming"),
        home_dir.join("AppData/Local"),
        home_dir.join("AppData/Local/Programs"),
        home_dir.join("AppData/Local/Microsoft"),
        home_dir.join("AppData/Local/Microsoft/WinGet"),
        home_dir.join("Library"),
        home_dir.join("Library/Application Support"),
        home_dir.join("Library/Caches"),
        home_dir.join("Library/Logs"),
        home_dir.join("Library/LaunchAgents"),
        home_dir.join("Library/Preferences"),
        home_dir.join("Applications"),
    ];
    if forbidden_roots.iter().any(|f| f == target) {
        bail!(
            "refusing to delete protected top-level user directory: {}",
            target.display()
        );
    }

    delete_entry_no_follow(target)
}

fn delete_entry_no_follow(path: &Path) -> Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    let ft = meta.file_type();

    if crate::platform::is_link_or_junction(&meta) {
        // Unlink the symlink/junction without touching its target directory or file!
        if fs::remove_file(path).is_err() {
            fs::remove_dir(path)?;
        }
        return Ok(0);
    }

    if ft.is_file() {
        let len = meta.len();
        fs::remove_file(path)?;
        return Ok(len);
    }

    if ft.is_dir() {
        let mut freed = 0u64;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            freed = freed.saturating_add(delete_entry_no_follow(&entry.path())?);
        }
        fs::remove_dir(path)?;
        return Ok(freed);
    }

    let _ = fs::remove_file(path);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::agent_manager::{AgentPresence, scan_agent_inventory};
    use tempfile::TempDir;

    #[test]
    fn safe_slim_cleans_cache_and_optional_sessions_while_preserving_auth_and_runtime_packages() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        let codex_dir = paths.home_dir.join(".codex");
        fs::create_dir_all(codex_dir.join("cache")).unwrap();
        fs::create_dir_all(codex_dir.join("log")).unwrap();
        fs::create_dir_all(codex_dir.join("packages/standalone")).unwrap();
        fs::write(codex_dir.join("auth.json"), r#"{"token":"secret"}"#).unwrap();
        fs::write(codex_dir.join("config.toml"), "model = 'gpt-5'\n").unwrap();
        fs::write(codex_dir.join("cache/data.bin"), vec![b'x'; 1024]).unwrap();
        fs::write(codex_dir.join("log/app.log"), vec![b'l'; 512]).unwrap();
        fs::write(codex_dir.join("history.jsonl"), vec![b'h'; 256]).unwrap();
        fs::write(
            codex_dir.join("packages/standalone/codex"),
            vec![b'b'; 2048],
        )
        .unwrap();

        // 1. SafeSlim without sessions
        let snap = scan_agent_inventory(&paths, false);
        let item = snap.get(ManagedAgentId::Codex).unwrap();
        let res1 = plan_or_clean_agent_data(
            &paths,
            item,
            AgentCleanMode::SafeSlim {
                include_sessions: false,
            },
            false,
        );
        assert!(res1.ok);
        assert_eq!(res1.freed_bytes, 1024 + 512);
        assert!(!codex_dir.join("cache").exists());
        assert!(!codex_dir.join("log").exists());
        assert!(codex_dir.join("history.jsonl").exists());
        assert!(codex_dir.join("auth.json").exists());
        assert!(codex_dir.join("packages/standalone/codex").exists());

        // 2. SafeSlim WITH sessions
        let snap2 = scan_agent_inventory(&paths, false);
        let item2 = snap2.get(ManagedAgentId::Codex).unwrap();
        let res2 = plan_or_clean_agent_data(
            &paths,
            item2,
            AgentCleanMode::SafeSlim {
                include_sessions: true,
            },
            false,
        );
        assert!(res2.ok);
        assert_eq!(res2.freed_bytes, 256);
        assert!(!codex_dir.join("history.jsonl").exists());
        assert!(codex_dir.join("auth.json").exists());
        assert!(codex_dir.join("config.toml").exists());
        assert!(codex_dir.join("packages/standalone/codex").exists());
    }

    #[test]
    fn full_reset_snapshots_configs_preserves_symlinked_preen_skill_store_and_openclaw_workspace() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // Central Preen skill store target that MUST NEVER be deleted when unlinking agent skills
        let central_skill = paths.config_dir.join("skills/my-precious-skill");
        fs::create_dir_all(&central_skill).unwrap();
        let central_md = central_skill.join("SKILL.md");
        fs::write(&central_md, "# Precious Skill\n").unwrap();

        // OpenClaw user dir with config, symlinked skill, logs, workspace, and update-captures
        let claw_dir = paths.home_dir.join(".openclaw");
        fs::create_dir_all(claw_dir.join("skills")).unwrap();
        fs::create_dir_all(claw_dir.join("logs")).unwrap();
        fs::create_dir_all(claw_dir.join("workspace/project-a")).unwrap();
        fs::create_dir_all(paths.home_dir.join(".openclaw.update-captures")).unwrap();
        fs::write(claw_dir.join("openclaw.json"), r#"{"gateway":true}"#).unwrap();
        fs::write(claw_dir.join("logs/run.log"), "hello").unwrap();
        fs::write(claw_dir.join("workspace/project-a/keep.txt"), "user work").unwrap();
        fs::write(
            paths.home_dir.join(".openclaw.update-captures/cap.bin"),
            vec![b'z'; 300],
        )
        .unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&central_skill, claw_dir.join("skills/my-precious-skill"))
            .unwrap();

        let snap = scan_agent_inventory(&paths, false);
        let claw = snap.get(ManagedAgentId::OpenClaw).unwrap();
        let outcome = plan_or_clean_agent_data(
            &paths,
            claw,
            AgentCleanMode::FullReset {
                include_workspaces: false,
            },
            false,
        );
        assert!(outcome.ok);

        // 1. Central Preen skill store MUST remain completely intact!
        assert!(central_md.exists());
        assert_eq!(
            fs::read_to_string(&central_md).unwrap(),
            "# Precious Skill\n"
        );

        // 2. Protected OpenClaw workspace MUST remain intact while config/logs/captures are gone!
        assert!(claw_dir.join("workspace/project-a/keep.txt").exists());
        assert!(!claw_dir.join("openclaw.json").exists());
        assert!(!claw_dir.join("logs").exists());
        assert!(!paths.home_dir.join(".openclaw.update-captures").exists());

        // 3. Config backup snapshot was created
        let backup_parent = paths.data_dir.join("backups/agent-reset/openclaw");
        assert!(backup_parent.exists());

        // 4. Protected root guard rejects deleting home_dir or ~/.config
        assert!(safe_delete_path_within_home(&paths.home_dir, &paths.home_dir).is_err());
        assert!(
            safe_delete_path_within_home(&paths.home_dir, &paths.home_dir.join(".config")).is_err()
        );
    }

    #[test]
    fn full_reset_on_gemini_cli_clears_residual_while_preserving_antigravity_in_shared_dot_gemini()
    {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let home = &paths.home_dir;

        fs::create_dir_all(home.join(".gemini/antigravity-cli/brain")).unwrap();
        fs::create_dir_all(home.join(".gemini/config")).unwrap();
        fs::create_dir_all(home.join(".gemini/history")).unwrap();
        fs::create_dir_all(home.join(".gemini/tmp")).unwrap();
        fs::write(
            home.join(".gemini/antigravity-cli/brain/agy.md"),
            "keep agy",
        )
        .unwrap();
        fs::write(home.join(".gemini/config/mcp_config.json"), "{}").unwrap();
        fs::write(home.join(".gemini/settings.json"), r#"{"theme":"dark"}"#).unwrap();
        fs::write(home.join(".gemini/oauth_creds.json"), "token").unwrap();
        fs::write(home.join(".gemini/history/h1.json"), "chat").unwrap();
        fs::write(home.join(".gemini/tmp/c1.bin"), "tmp").unwrap();

        let snap_before = scan_agent_inventory(&paths, false);
        let gemini_before = snap_before.get(ManagedAgentId::GeminiCli).unwrap();
        assert_eq!(gemini_before.presence, AgentPresence::ResidualDataOnly);

        let res = plan_or_clean_agent_data(
            &paths,
            gemini_before,
            AgentCleanMode::FullReset {
                include_workspaces: false,
            },
            false,
        );
        assert!(res.ok);

        // Antigravity data inside ~/.gemini MUST remain 100% intact!
        assert_eq!(
            fs::read_to_string(home.join(".gemini/antigravity-cli/brain/agy.md")).unwrap(),
            "keep agy"
        );
        assert!(home.join(".gemini/config/mcp_config.json").exists());

        // Gemini CLI files are completely gone and Gemini CLI is now NotInstalled (0 residual)!
        let snap_after = scan_agent_inventory(&paths, false);
        let gemini_after = snap_after.get(ManagedAgentId::GeminiCli).unwrap();
        assert_eq!(gemini_after.presence, AgentPresence::NotInstalled);
        assert_eq!(gemini_after.total_data_bytes, 0);
    }

    #[test]
    fn kimi_cli_v2_tiered_cleanup_protects_bin_auth_worktrees_and_custom_home() {
        use crate::core::agent_manager::{AgentBinaryHit, AgentDataPathInfo, AgentPresence};

        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let home = &paths.home_dir;

        // Central Preen skill store target (must survive FullReset symlink unlink)
        let central_skill = paths.config_dir.join("skills/kimi-test");
        fs::create_dir_all(&central_skill).unwrap();
        fs::write(central_skill.join("SKILL.md"), "# Keep me\n").unwrap();

        let kimi_dir = home.join(".kimi-code");
        for rel in [
            "credentials",
            "skills",
            "cache/client-configs",
            "logs",
            "telemetry",
            "sessions/s1",
            "user-history",
            "bin",
            "worktrees/wt1",
        ] {
            fs::create_dir_all(kimi_dir.join(rel)).unwrap();
        }
        fs::write(kimi_dir.join("config.toml"), "default_model = 'k2'\n").unwrap();
        fs::write(kimi_dir.join("tui.toml"), "theme = 'dark'\n").unwrap();
        fs::write(kimi_dir.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
        fs::write(kimi_dir.join("device_id"), "dev-123").unwrap();
        fs::write(kimi_dir.join("credentials/kimi-code.json"), "secret").unwrap();
        fs::write(
            kimi_dir.join("cache/client-configs/c.json"),
            vec![b'p'; 200],
        )
        .unwrap();
        fs::write(kimi_dir.join("logs/kimi-code.log"), vec![b'l'; 300]).unwrap();
        fs::write(kimi_dir.join("telemetry/t.jsonl"), vec![b'e'; 100]).unwrap();
        fs::write(kimi_dir.join("sessions/s1/events.jsonl"), vec![b'w'; 150]).unwrap();
        fs::write(kimi_dir.join("user-history/h.txt"), vec![b'u'; 50]).unwrap();
        fs::write(kimi_dir.join("bin/kimi"), vec![b'k'; 600]).unwrap();
        fs::write(kimi_dir.join("bin/rg"), vec![b'r'; 400]).unwrap();
        fs::write(kimi_dir.join("worktrees/wt1/keep.rs"), "worktree").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&central_skill, kimi_dir.join("skills/kimi-test")).unwrap();

        // 1. SafeSlim without sessions
        let snap1 = scan_agent_inventory(&paths, false);
        let k1 = snap1.get(ManagedAgentId::KimiCli).unwrap();
        let slim1 = plan_or_clean_agent_data(
            &paths,
            k1,
            AgentCleanMode::SafeSlim {
                include_sessions: false,
            },
            false,
        );
        assert!(slim1.ok);
        assert!(!kimi_dir.join("cache").exists());
        assert!(!kimi_dir.join("logs").exists());
        assert!(!kimi_dir.join("telemetry").exists());
        assert!(kimi_dir.join("sessions").exists());
        assert!(kimi_dir.join("user-history").exists());
        assert!(kimi_dir.join("config.toml").exists());
        assert!(kimi_dir.join("tui.toml").exists());
        assert!(kimi_dir.join("mcp.json").exists());
        assert!(kimi_dir.join("credentials/kimi-code.json").exists());
        assert!(kimi_dir.join("bin/kimi").exists());
        assert!(kimi_dir.join("bin/rg").exists());
        assert!(kimi_dir.join("worktrees/wt1/keep.rs").exists());

        // 2. FullReset preserves bin/, worktrees/, and central skill store target; snapshots configs
        let snap2 = scan_agent_inventory(&paths, false);
        let k2 = snap2.get(ManagedAgentId::KimiCli).unwrap();
        let reset = plan_or_clean_agent_data(
            &paths,
            k2,
            AgentCleanMode::FullReset {
                include_workspaces: false,
            },
            false,
        );
        assert!(reset.ok);
        assert!(central_skill.join("SKILL.md").exists());
        assert!(kimi_dir.join("bin/kimi").exists());
        assert!(kimi_dir.join("bin/rg").exists());
        assert!(kimi_dir.join("worktrees/wt1/keep.rs").exists());
        assert!(!kimi_dir.join("config.toml").exists());
        assert!(!kimi_dir.join("credentials").exists());
        assert!(paths.data_dir.join("backups/agent-reset/kimi-cli").exists());

        // 3. Defense-in-depth: custom KIMI_CODE_HOME itself (and ancestors) NEVER targeted
        let custom_home = home.join("custom-kimi-code");
        fs::create_dir_all(custom_home.join("logs")).unwrap();
        fs::write(custom_home.join("logs/kimi-code.log"), "log").unwrap();
        fs::write(custom_home.join("unrelated.txt"), "keep").unwrap();
        let fake_item = AgentInventoryItem {
            id: ManagedAgentId::KimiCli,
            presence: AgentPresence::ResidualDataOnly,
            binaries: Vec::new(),
            root_data_dirs: vec![home.clone(), custom_home.clone(), custom_home.join("logs")],
            data_paths: vec![AgentDataPathInfo {
                label_zh: "logs".into(),
                label_en: "logs".into(),
                path: custom_home.join("logs"),
                category: AgentDataCategory::CacheAndLogs,
                exists: true,
                is_file: false,
                size_bytes: 100,
                direct_cleanable: true,
            }],
            total_data_bytes: 100,
            reclaimable_slim_bytes: 100,
            reclaimable_with_sessions_bytes: 100,
            can_uninstall_binary: false,
        };
        let targets = collect_clean_targets_with_kimi_home(
            &paths,
            &fake_item,
            AgentCleanMode::FullReset {
                include_workspaces: true,
            },
            Some(&custom_home),
        );
        assert!(!targets.contains(home));
        assert!(!targets.contains(&custom_home));
        assert!(!targets.contains(&custom_home.join("unrelated.txt")));
        assert!(targets.contains(&custom_home.join("logs")));

        // 3b. When KIMI_CODE_HOME is home itself or a symlink, refuse targets inside it
        fs::create_dir_all(home.join("logs")).unwrap();
        let home_alias_item = AgentInventoryItem {
            root_data_dirs: vec![home.clone(), home.join("logs")],
            ..fake_item.clone()
        };
        let home_targets = collect_clean_targets_with_kimi_home(
            &paths,
            &home_alias_item,
            AgentCleanMode::FullReset {
                include_workspaces: true,
            },
            Some(home),
        );
        assert!(home_targets.is_empty());

        #[cfg(unix)]
        {
            let link_home = home.join("kimi-link");
            std::os::unix::fs::symlink(&custom_home, &link_home).unwrap();
            let link_item = AgentInventoryItem {
                root_data_dirs: vec![link_home.clone(), link_home.join("logs")],
                ..fake_item
            };
            let link_targets = collect_clean_targets_with_kimi_home(
                &paths,
                &link_item,
                AgentCleanMode::FullReset {
                    include_workspaces: true,
                },
                Some(&link_home),
            );
            assert!(link_targets.is_empty());
        }

        // 4. Uninstall dry-run for npm channel uses `@moonshot-ai/kimi-code` (never uv!)
        let npm_item = AgentInventoryItem {
            id: ManagedAgentId::KimiCli,
            presence: AgentPresence::Installed,
            binaries: vec![AgentBinaryHit {
                command_name: "kimi".into(),
                path: home.join(".npm-global/bin/kimi"),
                resolved_path: home
                    .join(".npm-global/lib/node_modules/@moonshot-ai/kimi-code/dist/main.mjs"),
                channel: AgentInstallChannel::Npm,
                version: Some("2.11.1".into()),
                is_primary: true,
                is_symlink: true,
            }],
            root_data_dirs: Vec::new(),
            data_paths: Vec::new(),
            total_data_bytes: 0,
            reclaimable_slim_bytes: 0,
            reclaimable_with_sessions_bytes: 0,
            can_uninstall_binary: true,
        };
        let npm_uninstall = plan_or_uninstall_agent(
            &paths,
            &npm_item,
            AgentUninstallOptions {
                purge_user_data: false,
                dry_run: true,
            },
        );
        assert!(npm_uninstall.ok);
        assert!(
            npm_uninstall
                .executed_commands
                .iter()
                .any(|c| c.contains("uninstall -g @moonshot-ai/kimi-code"))
        );
        assert!(
            !npm_uninstall
                .executed_commands
                .iter()
                .any(|c| c.contains("uv"))
        );

        // 5. Uninstall dry-run for native binary removes only `~/.kimi-code/bin/kimi`, not `bin/`
        let native_item = AgentInventoryItem {
            id: ManagedAgentId::KimiCli,
            presence: AgentPresence::Installed,
            binaries: vec![AgentBinaryHit {
                command_name: "kimi".into(),
                path: kimi_dir.join("bin/kimi"),
                resolved_path: kimi_dir.join("bin/kimi"),
                channel: AgentInstallChannel::NativeStandalone,
                version: Some("2.11.1".into()),
                is_primary: true,
                is_symlink: false,
            }],
            root_data_dirs: Vec::new(),
            data_paths: Vec::new(),
            total_data_bytes: 0,
            reclaimable_slim_bytes: 0,
            reclaimable_with_sessions_bytes: 0,
            can_uninstall_binary: true,
        };
        let native_uninstall = plan_or_uninstall_agent(
            &paths,
            &native_item,
            AgentUninstallOptions {
                purge_user_data: false,
                dry_run: true,
            },
        );
        assert!(native_uninstall.ok);
        assert_eq!(
            native_uninstall.affected_paths,
            vec![kimi_dir.join("bin/kimi")]
        );
    }
}
