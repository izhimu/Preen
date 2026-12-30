//! Cross-platform AI Agent binary & user-directory discovery engine.
//!
//! Scans mainstream CLI and Desktop/IDE coding agents (Claude Code, Codex, Gemini CLI, OpenCode,
//! Pi, Oh My Pi `omp`, OpenClaw, Qwen Code, Goose, Aider, Factory Droid, Amp, Crush, Kiro,
//! Kimi Code CLI, Antigravity, Cursor, Windsurf, Claude Desktop, Trae, Zed, VS Code) across both executable
//! search paths (`PATH` + GUI-missed user shims like `~/.local/bin`, `~/.bun/bin`,
//! `~/.npm-global/bin`, `fnm`, `nvm`, `pnpm`, `cargo`, Homebrew) and user state/config/cache
//! directories.

use std::{
    collections::HashSet,
    env,
    ffi::OsString,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::{core::model::AgentId, i18n::Language, platform::PreenPaths};

const SIZE_SCAN_MAX_DEPTH: usize = 8;
const SIZE_SCAN_MAX_ENTRIES: usize = 100_000;
pub const DEFAULT_VERSION_PROBE_TIMEOUT: Duration = Duration::from_millis(1800);

/// Target operating system layout for cross-platform path & binary discovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostOs {
    Linux,
    MacOs,
    Windows,
}

impl HostOs {
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Canonical catalog of 22 mainstream CLI and Desktop/IDE AI agents managed by Preen.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ManagedAgentId {
    ClaudeCode,
    Codex,
    GeminiCli,
    OpenCode,
    Pi,
    Omp,
    OpenClaw,
    QwenCode,
    Goose,
    Aider,
    Droid,
    Amp,
    Crush,
    KiroCli,
    KimiCli,
    Antigravity,
    Cursor,
    Windsurf,
    ClaudeDesktop,
    Trae,
    Zed,
    VsCode,
}

impl ManagedAgentId {
    pub const ALL: &'static [Self] = &[
        Self::ClaudeCode,
        Self::Codex,
        Self::GeminiCli,
        Self::OpenCode,
        Self::Pi,
        Self::Omp,
        Self::OpenClaw,
        Self::QwenCode,
        Self::Goose,
        Self::Aider,
        Self::Droid,
        Self::Amp,
        Self::Crush,
        Self::KiroCli,
        Self::KimiCli,
        Self::Antigravity,
        Self::Cursor,
        Self::Windsurf,
        Self::ClaudeDesktop,
        Self::Trae,
        Self::Zed,
        Self::VsCode,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Omp => "omp",
            Self::OpenClaw => "openclaw",
            Self::QwenCode => "qwen-code",
            Self::Goose => "goose",
            Self::Aider => "aider",
            Self::Droid => "droid",
            Self::Amp => "amp",
            Self::Crush => "crush",
            Self::KiroCli => "kiro-cli",
            Self::KimiCli => "kimi-cli",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::ClaudeDesktop => "claude-desktop",
            Self::Trae => "trae",
            Self::Zed => "zed",
            Self::VsCode => "vscode",
        }
    }

    pub fn from_cli_name(name: &str) -> Option<Self> {
        let normalized = name.trim().to_ascii_lowercase();
        let normalized = normalized
            .strip_suffix(".exe")
            .or_else(|| normalized.strip_suffix(".cmd"))
            .or_else(|| normalized.strip_suffix(".bat"))
            .unwrap_or(&normalized);

        match normalized {
            "claude" | "claude-code" => Some(Self::ClaudeCode),
            "codex" | "openai-codex" => Some(Self::Codex),
            "gemini" | "gemini-cli" => Some(Self::GeminiCli),
            "opencode" | "opencode-ai" => Some(Self::OpenCode),
            "pi" | "pi-coding-agent" => Some(Self::Pi),
            "omp" | "oh-my-pi" => Some(Self::Omp),
            "openclaw" | "clawdbot" => Some(Self::OpenClaw),
            "qwen" | "qwen-code" => Some(Self::QwenCode),
            "goose" | "block-goose-cli" => Some(Self::Goose),
            "aider" | "aider-chat" => Some(Self::Aider),
            "droid" | "factory" | "factory-droid" => Some(Self::Droid),
            "amp" => Some(Self::Amp),
            "crush" => Some(Self::Crush),
            "kiro-cli" | "kiro" => Some(Self::KiroCli),
            "kimi" | "kimi-cli" | "kimi-code" | "kimi-code-cli" => Some(Self::KimiCli),
            "agy" | "antigravity" => Some(Self::Antigravity),
            "cursor" => Some(Self::Cursor),
            "windsurf" => Some(Self::Windsurf),
            "claude-desktop" => Some(Self::ClaudeDesktop),
            "trae" => Some(Self::Trae),
            "zed" => Some(Self::Zed),
            "code" | "vscode" | "vs-code" => Some(Self::VsCode),
            _ => None,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::GeminiCli => "Gemini CLI",
            Self::OpenCode => "OpenCode",
            Self::Pi => "Pi",
            Self::Omp => "OMP (Oh My Pi)",
            Self::OpenClaw => "OpenClaw",
            Self::QwenCode => "Qwen Code",
            Self::Goose => "Goose",
            Self::Aider => "Aider",
            Self::Droid => "Factory Droid",
            Self::Amp => "Amp",
            Self::Crush => "Crush",
            Self::KiroCli => "Kiro CLI",
            Self::KimiCli => "Kimi Code CLI",
            Self::Antigravity => "Antigravity",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::Trae => "Trae",
            Self::Zed => "Zed",
            Self::VsCode => "VS Code",
        }
    }

    pub const fn is_cli_centric(self) -> bool {
        matches!(
            self,
            Self::ClaudeCode
                | Self::Codex
                | Self::GeminiCli
                | Self::OpenCode
                | Self::Pi
                | Self::Omp
                | Self::OpenClaw
                | Self::QwenCode
                | Self::Goose
                | Self::Aider
                | Self::Droid
                | Self::Amp
                | Self::Crush
                | Self::KiroCli
                | Self::KimiCli
                | Self::Antigravity
        )
    }

    pub const fn linked_adapter(self) -> Option<AgentId> {
        match self {
            Self::ClaudeCode => Some(AgentId::ClaudeCode),
            Self::Codex => Some(AgentId::Codex),
            Self::GeminiCli => Some(AgentId::GeminiCli),
            Self::OpenCode => Some(AgentId::OpenCode),
            Self::Omp => Some(AgentId::Omp),
            Self::Pi => Some(AgentId::Pi),
            Self::KiroCli => Some(AgentId::Kiro),
            Self::KimiCli => Some(AgentId::KimiCli),
            Self::Antigravity => Some(AgentId::Antigravity),
            Self::Cursor => Some(AgentId::Cursor),
            Self::Windsurf => Some(AgentId::Windsurf),
            Self::ClaudeDesktop => Some(AgentId::ClaudeDesktop),
            Self::Trae => Some(AgentId::Trae),
            Self::Zed => Some(AgentId::Zed),
            Self::VsCode => Some(AgentId::VsCodeCopilot),
            Self::OpenClaw
            | Self::QwenCode
            | Self::Goose
            | Self::Aider
            | Self::Droid
            | Self::Amp
            | Self::Crush => None,
        }
    }

    pub const fn summary_localized(self, loc: Language) -> &'static str {
        match self {
            Self::ClaudeCode => loc.tr(
                "Anthropic 官方终端编码 Agent，支持 Skills、Hooks 与 MCP 协同。",
                "Anthropic official terminal coding agent with Skills, Hooks, and MCP support.",
            ),
            Self::Codex => loc.tr(
                "OpenAI 终端编码与沙箱执行 Agent（支持独立包与 npm/Bun 全局安装）。",
                "OpenAI terminal coding and sandboxed execution agent.",
            ),
            Self::GeminiCli => loc.tr(
                "Google Gemini 开源终端编码 Agent，管理 OAuth 凭证、Skills 与 MCP。",
                "Google Gemini open-source terminal coding agent.",
            ),
            Self::OpenCode => loc.tr(
                "开源多模型客户端-服务端终端编程 Agent，支持内置 upgrade 与插件生态。",
                "Open-source multi-model client-server terminal coding agent.",
            ),
            Self::Pi => loc.tr(
                "极简高可扩展终端编程框架（@mariozechner/pi-coding-agent，配置位于 ~/.pi/agent）。",
                "Minimal extensible terminal coding harness (@mariozechner/pi-coding-agent).",
            ),
            Self::Omp => loc.tr(
                "Oh My Pi 原生增强型终端编码 Agent，内置 Rust 工具核、LSP、调试器与子代理。",
                "Oh My Pi native-accelerated coding agent with built-in LSP, debugger, and subagents.",
            ),
            Self::OpenClaw => loc.tr(
                "本地自托管多通道 AI 网关与常驻工作区 Agent（含 Gateway 服务、State 与 Workspace）。",
                "Self-hosted AI gateway and persistent workspace agent.",
            ),
            Self::QwenCode => loc.tr(
                "通义千问 Qwen3-Coder 终端代理式编码工具（配置位于 ~/.qwen）。",
                "Qwen3-Coder terminal agentic coding CLI (~/.qwen).",
            ),
            Self::Goose => loc.tr(
                "Block 开源本地开发者 Agent，支持扩展插件、定时任务与内置 goose update。",
                "Block open-source extensible local developer agent.",
            ),
            Self::Aider => loc.tr(
                "基于 Git 提交感知的终端 AI 结对编程命令行工具（uv / pipx / Homebrew）。",
                "Git-aware terminal AI pair programming CLI.",
            ),
            Self::Droid => loc.tr(
                "Factory AI 终端自主软件工程 Agent（droid CLI，配置位于 ~/.factory）。",
                "Factory AI autonomous software engineering terminal agent.",
            ),
            Self::Amp => loc.tr(
                "Sourcegraph Amp 终端与编辑器协同编程 Agent。",
                "Sourcegraph Amp terminal and editor coding agent.",
            ),
            Self::Crush => loc.tr(
                "Charmbracelet 出品的终端多模型编程助手（@charmland/crush）。",
                "Charmbracelet terminal multi-model coding agent (@charmland/crush).",
            ),
            Self::KiroCli => loc.tr(
                "AWS Kiro 规范驱动终端 AI 开发代理。",
                "AWS Kiro spec-driven terminal AI development agent.",
            ),
            Self::KimiCli => loc.tr(
                "Moonshot Kimi Code CLI 2.x 终端编程代理（npm @moonshot-ai/kimi-code 或原生 ~/.kimi-code/bin/kimi；数据位于 KIMI_CODE_HOME）。",
                "Moonshot Kimi Code CLI 2.x terminal coding agent (npm @moonshot-ai/kimi-code or native ~/.kimi-code/bin/kimi; data in KIMI_CODE_HOME).",
            ),
            Self::Antigravity => loc.tr(
                "Google Antigravity 代理式开发环境与 agy 命令行工具。",
                "Google Antigravity agentic IDE and agy CLI.",
            ),
            Self::Cursor => loc.tr(
                "Cursor AI 代码编辑器（管理 ~/.cursor 技能挂载、MCP 与本地缓存）。",
                "Cursor AI code editor (manages ~/.cursor skills, MCP, and caches).",
            ),
            Self::Windsurf => loc.tr(
                "Windsurf 代理式 IDE（管理 ~/.codeium/windsurf 配置与缓存目录）。",
                "Windsurf agentic IDE (manages ~/.codeium/windsurf config and caches).",
            ),
            Self::ClaudeDesktop => loc.tr(
                "Anthropic Claude 桌面客户端（管理本地 MCP 配置与应用日志缓存）。",
                "Anthropic Claude Desktop client (manages MCP config and app logs).",
            ),
            Self::Trae => loc.tr(
                "Trae AI 集成开发环境（管理用户配置、Skills 与缓存目录）。",
                "Trae AI IDE (manages user config, skills, and cache directories).",
            ),
            Self::Zed => loc.tr(
                "Zed 高性能代码编辑器与 ACP 代理宿主。",
                "Zed high-performance editor and ACP agent host.",
            ),
            Self::VsCode => loc.tr(
                "Visual Studio Code 与 GitHub Copilot Agent 宿主环境。",
                "Visual Studio Code and GitHub Copilot agent host.",
            ),
        }
    }

    pub const fn cli_binary_names(self) -> &'static [&'static str] {
        match self {
            Self::ClaudeCode => &["claude"],
            Self::Codex => &["codex"],
            Self::GeminiCli => &["gemini"],
            Self::OpenCode => &["opencode"],
            Self::Pi => &["pi"],
            Self::Omp => &["omp"],
            Self::OpenClaw => &["openclaw"],
            Self::QwenCode => &["qwen"],
            Self::Goose => &["goose"],
            Self::Aider => &["aider"],
            Self::Droid => &["droid"],
            Self::Amp => &["amp"],
            Self::Crush => &["crush"],
            Self::KiroCli => &["kiro-cli", "kiro"],
            Self::KimiCli => &["kimi"],
            Self::Antigravity => &["agy", "antigravity"],
            Self::Cursor => &["cursor"],
            Self::Windsurf => &["windsurf"],
            Self::ClaudeDesktop => &["claude-desktop"],
            Self::Trae => &["trae"],
            Self::Zed => &["zed", "zeditor"],
            Self::VsCode => &["code", "code-insiders"],
        }
    }

    pub const fn npm_package(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("@anthropic-ai/claude-code"),
            Self::Codex => Some("@openai/codex"),
            Self::GeminiCli => Some("@google/gemini-cli"),
            Self::OpenCode => Some("opencode-ai"),
            Self::KimiCli => Some("@moonshot-ai/kimi-code"),
            Self::Pi => Some("@mariozechner/pi-coding-agent"),
            Self::Omp => Some("@oh-my-pi/pi-coding-agent"),
            Self::OpenClaw => Some("openclaw"),
            Self::QwenCode => Some("@qwen-code/qwen-code"),
            Self::Amp => Some("@sourcegraph/amp"),
            Self::Crush => Some("@charmland/crush"),
            _ => None,
        }
    }

    pub const fn brew_formula(self) -> Option<(&'static str, bool)> {
        match self {
            Self::ClaudeCode => Some(("claude-code", true)),
            Self::Codex => Some(("codex", true)),
            Self::GeminiCli => Some(("gemini-cli", false)),
            Self::OpenCode => Some(("opencode", false)),
            Self::Omp => Some(("can1357/tap/omp", false)),
            Self::OpenClaw => Some(("openclaw", false)),
            Self::QwenCode => Some(("qwen-code", false)),
            Self::Goose => Some(("block-goose-cli", false)),
            Self::Aider => Some(("aider", false)),
            Self::Crush => Some(("charmbracelet/tap/crush", false)),
            _ => None,
        }
    }

    pub const fn pypi_package(self) -> Option<&'static str> {
        match self {
            Self::Aider => Some("aider-chat"),
            _ => None,
        }
    }

    /// Exact case-sensitive WinGet package identifier (used with `winget ... --id <ID> -e`).
    pub const fn winget_id(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("Anthropic.ClaudeCode"),
            Self::Goose => Some("AgenticAIFoundation.gooseCLI"),
            Self::Crush => Some("charmbracelet.crush"),
            _ => None,
        }
    }

    /// Scoop manifest name on Windows (`scoop update <name>` / `scoop uninstall <name>`).
    pub const fn scoop_package(self) -> Option<&'static str> {
        match self {
            Self::OpenCode => Some("opencode"),
            Self::Goose => Some("goose"),
            Self::Aider => Some("aider"),
            Self::Crush => Some("crush"),
            _ => None,
        }
    }
}

/// Package manager or distribution channel that installed a detected agent binary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentInstallChannel {
    NativeStandalone,
    Npm,
    Bun,
    Pnpm,
    Homebrew,
    Scoop,
    Uv,
    Pipx,
    Cargo,
    Winget,
    SystemApp,
    Unknown,
}

impl AgentInstallChannel {
    pub const fn label_localized(self, loc: Language) -> &'static str {
        match self {
            Self::NativeStandalone => loc.tr("独立安装", "Standalone"),
            Self::Npm => "npm",
            Self::Bun => "Bun",
            Self::Pnpm => "pnpm",
            Self::Homebrew => "Homebrew",
            Self::Scoop => "Scoop",
            Self::Uv => "uv",
            Self::Pipx => "pipx",
            Self::Cargo => "Cargo",
            Self::Winget => "WinGet",
            Self::SystemApp => loc.tr("桌面应用", "Desktop App"),
            Self::Unknown => loc.tr("本地命令", "Local Bin"),
        }
    }
}

/// Installation and local-data presence state for an agent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentPresence {
    Installed,
    ResidualDataOnly,
    NotInstalled,
}

impl AgentPresence {
    pub const fn label_localized(self, loc: Language) -> &'static str {
        match self {
            Self::Installed => loc.tr("已安装", "Installed"),
            Self::ResidualDataOnly => loc.tr("仅残留数据", "Residual Data"),
            Self::NotInstalled => loc.tr("未安装", "Not Installed"),
        }
    }
}

/// Semantic category for an agent's user-directory files and subdirectories.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentDataCategory {
    ConfigAndAuth,
    CacheAndLogs,
    HistoryAndSessions,
    RuntimePackages,
    WorkspaceData,
}

impl AgentDataCategory {
    pub const fn label_localized(self, loc: Language) -> &'static str {
        match self {
            Self::ConfigAndAuth => loc.tr("配置与凭证", "Config & Auth"),
            Self::CacheAndLogs => loc.tr("缓存与日志", "Cache & Logs"),
            Self::HistoryAndSessions => loc.tr("会话与历史", "Sessions & History"),
            Self::RuntimePackages => loc.tr("运行时包", "Runtime Packages"),
            Self::WorkspaceData => loc.tr("工作区数据", "Workspace Data"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentBinaryHit {
    pub command_name: String,
    pub path: PathBuf,
    pub resolved_path: PathBuf,
    pub channel: AgentInstallChannel,
    pub version: Option<String>,
    pub is_primary: bool,
    pub is_symlink: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentDataPathInfo {
    pub label_zh: String,
    pub label_en: String,
    pub path: PathBuf,
    pub category: AgentDataCategory,
    pub exists: bool,
    pub is_file: bool,
    /// Non-overlapping byte count attributed to this entry (excluding children tracked separately).
    pub size_bytes: u64,
    /// Whether `SafeSlim` / `FullReset` may delete this exact path directly.
    /// When `false` on a parent root directory that also has carved-out `RuntimePackages` or
    /// `WorkspaceData` children, `FullReset` cleans non-protected children individually.
    pub direct_cleanable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentInventoryItem {
    pub id: ManagedAgentId,
    pub presence: AgentPresence,
    pub binaries: Vec<AgentBinaryHit>,
    /// All top-level user directories/files associated with this agent.
    pub root_data_dirs: Vec<PathBuf>,
    /// Disjoint categorized paths for UI display and safe slimming.
    pub data_paths: Vec<AgentDataPathInfo>,
    pub total_data_bytes: u64,
    pub reclaimable_slim_bytes: u64,
    pub reclaimable_with_sessions_bytes: u64,
    pub can_uninstall_binary: bool,
}

impl AgentInventoryItem {
    pub fn primary_binary(&self) -> Option<&AgentBinaryHit> {
        self.binaries.first()
    }

    pub fn primary_channel(&self) -> Option<AgentInstallChannel> {
        self.binaries.first().map(|b| b.channel).or_else(|| {
            (self.presence == AgentPresence::Installed).then_some(AgentInstallChannel::SystemApp)
        })
    }

    pub fn active_version(&self) -> Option<&str> {
        self.binaries.iter().find_map(|b| b.version.as_deref())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentInventorySnapshot {
    pub scanned_at: String,
    pub probed_versions: bool,
    pub items: Vec<AgentInventoryItem>,
    pub installed_count: usize,
    pub residual_count: usize,
    pub total_data_bytes: u64,
    pub total_reclaimable_slim_bytes: u64,
}

impl AgentInventorySnapshot {
    pub fn get(&self, id: ManagedAgentId) -> Option<&AgentInventoryItem> {
        self.items.iter().find(|i| i.id == id)
    }
}

/// Formats byte counts into compact human-readable strings (`0 B`, `4.2 KB`, `148.5 MB`, `1.24 GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;

    if bytes == 0 {
        "0 B".to_string()
    } else if bytes < 1024 {
        format!("{bytes} B")
    } else if (bytes as f64) < MB {
        format!("{:.1} KB", (bytes as f64) / KB)
    } else if (bytes as f64) < GB {
        format!("{:.1} MB", (bytes as f64) / MB)
    } else {
        format!("{:.2} GB", (bytes as f64) / GB)
    }
}

/// Collects candidate executable search directories in priority order for the active OS.
///
/// When `paths.is_sandboxed()` is `true`, strictly restricts discovery to directories inside
/// `paths.home_dir` so unit and integration tests never leak host binaries.
pub fn collect_candidate_bin_dirs(paths: &PreenPaths) -> Vec<PathBuf> {
    collect_candidate_bin_dirs_for_os(paths, HostOs::current())
}

pub fn collect_candidate_bin_dirs_for_os(paths: &PreenPaths, os: HostOs) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let mut push_dir = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            dirs.push(p);
        }
    };

    if !paths.is_sandboxed()
        && let Some(path_os) = env::var_os("PATH")
    {
        for entry in env::split_paths(&path_os) {
            push_dir(entry);
        }
    }

    let home = &paths.home_dir;
    for rel in [
        ".local/bin",
        ".claude/local",
        ".bun/bin",
        ".npm-global/bin",
        ".local/share/pnpm",
        ".opencode/bin",
        ".kimi-code/bin",
        ".cargo/bin",
        ".volta/bin",
        ".local/share/mise/shims",
        ".asdf/shims",
        ".nix-profile/bin",
    ] {
        push_dir(home.join(rel));
    }

    // Dynamic Node version managers (fnm & nvm):
    // Note: Unix fnm uses `installation/bin`, whereas Windows fnm places `.cmd`/`node.exe`
    // directly inside `installation/`. Support both layouts seamlessly!
    let mut fnm_roots = vec![
        home.join(".local/share/fnm/node-versions"),
        home.join(".fnm/node-versions"),
    ];
    if os == HostOs::Windows {
        fnm_roots.push(home.join("AppData/Roaming/fnm/node-versions"));
        fnm_roots.push(home.join("AppData/Local/fnm/node-versions"));
    }
    for root in fnm_roots {
        for sub in sorted_subdirs_desc(&root) {
            let unix_bin = sub.join("installation").join("bin");
            let win_inst = sub.join("installation");
            if unix_bin.is_dir() {
                push_dir(unix_bin);
            } else if win_inst.is_dir() {
                push_dir(win_inst);
            }
        }
    }
    for sub in sorted_subdirs_desc(&home.join(".nvm/versions/node")) {
        let bin = sub.join("bin");
        if bin.is_dir() {
            push_dir(bin);
        }
    }

    match os {
        HostOs::Windows => {
            push_dir(home.join("AppData/Roaming/npm"));
            push_dir(home.join("AppData/Local/pnpm"));
            push_dir(home.join("scoop/shims"));
            push_dir(home.join("AppData/Local/Microsoft/WinGet/Links"));
            push_dir(home.join("AppData/Local/omp"));
            push_dir(home.join("AppData/Local/Programs/OpenAI/Codex/bin"));
            push_dir(home.join("AppData/Local/Programs/claude/bin"));
            push_dir(home.join("AppData/Local/Programs/cursor/resources/app/bin"));
            push_dir(home.join("AppData/Local/Programs/Windsurf/bin"));
            push_dir(home.join("AppData/Local/Programs/Antigravity/bin"));
            push_dir(home.join("AppData/Local/Programs/Trae/bin"));
            push_dir(home.join("AppData/Local/Programs/Zed/bin"));
            push_dir(home.join("AppData/Local/Programs/Kiro/bin"));
            push_dir(home.join("AppData/Local/Programs/Microsoft VS Code/bin"));
            push_dir(home.join("AppData/Local/Programs/Microsoft VS Code Insiders/bin"));

            // nvm-windows keeps version directories directly under `%APPDATA%\nvm\vX.Y.Z`
            for sub in sorted_subdirs_desc(&home.join("AppData/Roaming/nvm")) {
                push_dir(sub);
            }
            if !paths.is_sandboxed() {
                if let Some(nvm_sym) = env::var_os("NVM_SYMLINK") {
                    push_dir(PathBuf::from(nvm_sym));
                }
                push_dir(PathBuf::from(r"C:\Program Files\nodejs"));
                push_dir(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
            }
        }
        HostOs::MacOs => {
            push_dir(home.join("Library/pnpm"));
            for app in [
                "Cursor.app",
                "Windsurf.app",
                "Visual Studio Code.app",
                "Trae.app",
                "Antigravity.app",
            ] {
                push_dir(
                    home.join("Applications")
                        .join(app)
                        .join("Contents/Resources/app/bin"),
                );
            }
            if !paths.is_sandboxed() {
                for sys in [
                    "/opt/homebrew/bin",
                    "/usr/local/bin",
                    "/opt/local/bin",
                    "/nix/var/nix/profiles/default/bin",
                    "/Applications/Cursor.app/Contents/Resources/app/bin",
                    "/Applications/Windsurf.app/Contents/Resources/app/bin",
                    "/Applications/Visual Studio Code.app/Contents/Resources/app/bin",
                    "/Applications/Trae.app/Contents/Resources/app/bin",
                    "/Applications/Zed.app/Contents/MacOS",
                ] {
                    push_dir(PathBuf::from(sys));
                }
            }
        }
        HostOs::Linux => {
            push_dir(home.join(".local/share/flatpak/exports/bin"));
            if !paths.is_sandboxed() {
                for sys in [
                    "/usr/local/bin",
                    "/home/linuxbrew/.linuxbrew/bin",
                    "/nix/var/nix/profiles/default/bin",
                    "/snap/bin",
                    "/var/lib/flatpak/exports/bin",
                ] {
                    push_dir(PathBuf::from(sys));
                }
            }
        }
    }

    dirs
}

/// Builds an augmented `PATH` environment string for child process execution (including shebang
/// `#!/usr/bin/env node` resolution when Preen is launched from a desktop icon).
pub fn build_augmented_path_env(paths: &PreenPaths, extra_first: Option<&Path>) -> OsString {
    let mut list = Vec::new();
    if let Some(first) = extra_first {
        list.push(first.to_path_buf());
    }
    for d in collect_candidate_bin_dirs(paths) {
        if !list.iter().any(|x| x == &d) {
            list.push(d);
        }
    }
    env::join_paths(list).unwrap_or_default()
}

fn sorted_subdirs_desc(root: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v.reverse();
    v
}

/// Scans all 22 managed agents for executables, install channels, user data directories, and sizes.
///
/// When `probe_versions` is `false`, performs a fast non-blocking filesystem metadata scan.
/// When `probe_versions` is `true`, probes primary binary `--version` concurrently across threads.
pub fn scan_agent_inventory(paths: &PreenPaths, probe_versions: bool) -> AgentInventorySnapshot {
    scan_agent_inventory_for_os(paths, HostOs::current(), probe_versions)
}

pub fn scan_agent_inventory_for_os(
    paths: &PreenPaths,
    os: HostOs,
    probe_versions: bool,
) -> AgentInventorySnapshot {
    let bin_dirs = collect_candidate_bin_dirs_for_os(paths, os);

    let mut raw_items: Vec<AgentInventoryItem> = ManagedAgentId::ALL
        .iter()
        .map(|&agent| inspect_single_agent(paths, os, agent, &bin_dirs))
        .collect();

    if probe_versions {
        let targets: Vec<(usize, PathBuf)> = raw_items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                if !item.id.is_cli_centric() {
                    return None;
                }
                item.binaries.first().map(|b| (idx, b.path.clone()))
            })
            .collect();

        let paths_ref = paths.clone();
        let probed: Vec<(usize, Option<String>)> = thread::scope(|s| {
            let handles: Vec<_> = targets
                .into_iter()
                .map(|(idx, bin_path)| {
                    let p_clone = paths_ref.clone();
                    s.spawn(move || {
                        let ver = probe_binary_version(
                            &p_clone,
                            &bin_path,
                            DEFAULT_VERSION_PROBE_TIMEOUT,
                        );
                        (idx, ver)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });

        for (idx, ver) in probed {
            if let Some(first_bin) = raw_items[idx].binaries.first_mut() {
                first_bin.version = ver;
            }
        }
    }

    let mut installed_count = 0usize;
    let mut residual_count = 0usize;
    let mut total_data_bytes = 0u64;
    let mut total_reclaimable_slim_bytes = 0u64;

    for item in &raw_items {
        match item.presence {
            AgentPresence::Installed => installed_count += 1,
            AgentPresence::ResidualDataOnly => residual_count += 1,
            AgentPresence::NotInstalled => {}
        }
        total_data_bytes = total_data_bytes.saturating_add(item.total_data_bytes);
        total_reclaimable_slim_bytes =
            total_reclaimable_slim_bytes.saturating_add(item.reclaimable_slim_bytes);
    }

    AgentInventorySnapshot {
        scanned_at: Utc::now().to_rfc3339(),
        probed_versions: probe_versions,
        items: raw_items,
        installed_count,
        residual_count,
        total_data_bytes,
        total_reclaimable_slim_bytes,
    }
}

/// Millisecond-fast binary & desktop-bundle presence probe for `route pick` and `flow` commands,
/// avoiding recursive directory size walks across hundreds of thousands of IDE cache files.
pub fn scan_agent_presence_fast(paths: &PreenPaths) -> AgentInventorySnapshot {
    let os = HostOs::current();
    let bin_dirs = collect_candidate_bin_dirs(paths);
    let mut items = Vec::with_capacity(ManagedAgentId::ALL.len());
    let mut installed_count = 0usize;

    for &agent in ManagedAgentId::ALL {
        let binaries = discover_agent_binaries(agent, &bin_dirs, os);
        let desktop_app_present = detect_desktop_app_bundle(paths, agent, os);
        let presence = if !binaries.is_empty() || desktop_app_present {
            installed_count += 1;
            AgentPresence::Installed
        } else {
            AgentPresence::NotInstalled
        };
        let can_uninstall_binary = binaries
            .first()
            .is_some_and(|primary| supports_uninstall_via_channel(paths, agent, primary));
        items.push(AgentInventoryItem {
            id: agent,
            presence,
            binaries,
            root_data_dirs: Vec::new(),
            data_paths: Vec::new(),
            total_data_bytes: 0,
            reclaimable_slim_bytes: 0,
            reclaimable_with_sessions_bytes: 0,
            can_uninstall_binary,
        });
    }

    AgentInventorySnapshot {
        scanned_at: Utc::now().to_rfc3339(),
        probed_versions: false,
        items,
        installed_count,
        residual_count: 0,
        total_data_bytes: 0,
        total_reclaimable_slim_bytes: 0,
    }
}

fn inspect_single_agent(
    paths: &PreenPaths,
    os: HostOs,
    agent: ManagedAgentId,
    bin_dirs: &[PathBuf],
) -> AgentInventoryItem {
    let binaries = discover_agent_binaries(agent, bin_dirs, os);
    let (root_data_dirs, data_paths) = inspect_agent_data_paths_for_os(paths, agent, os);

    let any_data_exists = data_paths.iter().any(|d| d.exists);
    let total_data_bytes: u64 = data_paths
        .iter()
        .filter(|d| d.exists)
        .map(|d| d.size_bytes)
        .sum();
    let reclaimable_slim_bytes: u64 = data_paths
        .iter()
        .filter(|d| d.exists && d.direct_cleanable && d.category == AgentDataCategory::CacheAndLogs)
        .map(|d| d.size_bytes)
        .sum();
    let reclaimable_with_sessions_bytes: u64 = data_paths
        .iter()
        .filter(|d| {
            d.exists
                && d.direct_cleanable
                && matches!(
                    d.category,
                    AgentDataCategory::CacheAndLogs | AgentDataCategory::HistoryAndSessions
                )
        })
        .map(|d| d.size_bytes)
        .sum();

    let desktop_app_present = detect_desktop_app_bundle(paths, agent, os);
    let presence = if !binaries.is_empty() || desktop_app_present {
        AgentPresence::Installed
    } else if any_data_exists {
        AgentPresence::ResidualDataOnly
    } else {
        AgentPresence::NotInstalled
    };

    let can_uninstall_binary = binaries
        .first()
        .is_some_and(|primary| supports_uninstall_via_channel(paths, agent, primary));

    AgentInventoryItem {
        id: agent,
        presence,
        binaries,
        root_data_dirs,
        data_paths,
        total_data_bytes,
        reclaimable_slim_bytes,
        reclaimable_with_sessions_bytes,
        can_uninstall_binary,
    }
}

fn supports_uninstall_via_channel(
    paths: &PreenPaths,
    agent: ManagedAgentId,
    primary: &AgentBinaryHit,
) -> bool {
    match primary.channel {
        AgentInstallChannel::Bun | AgentInstallChannel::Npm | AgentInstallChannel::Pnpm => {
            agent.npm_package().is_some()
        }
        AgentInstallChannel::Homebrew => agent.brew_formula().is_some(),
        AgentInstallChannel::Scoop => agent.scoop_package().is_some(),
        AgentInstallChannel::Winget => agent.winget_id().is_some(),
        AgentInstallChannel::Uv | AgentInstallChannel::Pipx => agent.pypi_package().is_some(),
        AgentInstallChannel::NativeStandalone | AgentInstallChannel::Unknown => {
            // Only offer direct binary removal when the binary lives safely inside the user's home dir.
            primary.path.starts_with(&paths.home_dir)
                && matches!(
                    agent,
                    ManagedAgentId::ClaudeCode
                        | ManagedAgentId::Codex
                        | ManagedAgentId::GeminiCli
                        | ManagedAgentId::OpenCode
                        | ManagedAgentId::Pi
                        | ManagedAgentId::Omp
                        | ManagedAgentId::OpenClaw
                        | ManagedAgentId::QwenCode
                        | ManagedAgentId::Goose
                        | ManagedAgentId::Aider
                        | ManagedAgentId::Droid
                        | ManagedAgentId::Amp
                        | ManagedAgentId::Crush
                        | ManagedAgentId::KiroCli
                        | ManagedAgentId::KimiCli
                )
        }
        AgentInstallChannel::Cargo | AgentInstallChannel::SystemApp => false,
    }
}

fn discover_agent_binaries(
    agent: ManagedAgentId,
    bin_dirs: &[PathBuf],
    os: HostOs,
) -> Vec<AgentBinaryHit> {
    let names = agent.cli_binary_names();
    if names.is_empty() {
        return Vec::new();
    }

    let mut hits = Vec::new();
    let mut seen_wrapper_paths = HashSet::new();
    let mut seen_resolved_paths = HashSet::new();

    for dir in bin_dirs {
        for &cmd_name in names {
            for candidate in platform_executable_candidates_for_os(dir, cmd_name, os) {
                if !is_executable_file_for_os(&candidate, os) {
                    continue;
                }
                if !seen_wrapper_paths.insert(candidate.clone()) {
                    continue;
                }
                let is_symlink = fs::symlink_metadata(&candidate)
                    .map(|m| crate::platform::is_link_or_junction(&m))
                    .unwrap_or(false);
                let resolved_path =
                    fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());

                // Avoid duplicate hits when the exact same directory appears twice in PATH,
                // while preserving distinct wrapper locations if they differ in install channel.
                let channel = classify_install_channel(agent, &candidate, &resolved_path);
                let dedup_key = (resolved_path.clone(), channel);
                if !seen_resolved_paths.insert(dedup_key) {
                    continue;
                }

                let is_primary = hits.is_empty();
                hits.push(AgentBinaryHit {
                    command_name: cmd_name.to_string(),
                    path: candidate,
                    resolved_path,
                    channel,
                    version: None,
                    is_primary,
                    is_symlink,
                });
            }
        }
    }

    hits
}

fn platform_executable_candidates_for_os(dir: &Path, cmd_name: &str, os: HostOs) -> Vec<PathBuf> {
    if os == HostOs::Windows {
        vec![
            dir.join(format!("{cmd_name}.exe")),
            dir.join(format!("{cmd_name}.cmd")),
            dir.join(format!("{cmd_name}.bat")),
            dir.join(cmd_name),
        ]
    } else {
        vec![dir.join(cmd_name)]
    }
}

fn is_executable_file_for_os(path: &Path, os: HostOs) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if os == HostOs::Windows {
        // Ignore 0-byte WindowsApps App Execution Alias stubs that aren't real CLI installs.
        let norm = path
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if meta.len() == 0 && norm.contains("/microsoft/windowsapps/") {
            return false;
        }
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn classify_install_channel(
    agent: ManagedAgentId,
    wrapper_path: &Path,
    resolved_path: &Path,
) -> AgentInstallChannel {
    let combined = format!(
        "{}|{}",
        wrapper_path
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase(),
        resolved_path
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase()
    );

    if combined.contains("/.bun/") || combined.contains("/bun/install/") {
        return AgentInstallChannel::Bun;
    }
    if combined.contains("/scoop/shims/") || combined.contains("/scoop/apps/") {
        return AgentInstallChannel::Scoop;
    }
    if combined.contains("/microsoft/winget/")
        || combined.contains("/winget/links/")
        || combined.contains("/winget/packages/")
    {
        return AgentInstallChannel::Winget;
    }
    if combined.contains("/pnpm/")
        || combined.contains("/.local/share/pnpm/")
        || combined.contains("/appdata/local/pnpm/")
        || combined.contains("/library/pnpm/")
    {
        return AgentInstallChannel::Pnpm;
    }
    if combined.contains("/uv/tools/") {
        return AgentInstallChannel::Uv;
    }
    if combined.contains("/pipx/venvs/") {
        return AgentInstallChannel::Pipx;
    }
    if combined.contains("/.cargo/bin/") {
        return AgentInstallChannel::Cargo;
    }
    if combined.contains("/homebrew/")
        || combined.contains("/cellar/")
        || combined.contains("/linuxbrew/")
    {
        return AgentInstallChannel::Homebrew;
    }
    if combined.contains("/node_modules/")
        || combined.contains("/.npm-global/")
        || combined.contains("/.nvm/versions/node/")
        || combined.contains("/appdata/roaming/nvm/")
        || combined.contains("/fnm/node-versions/")
        || combined.contains("/appdata/roaming/npm/")
        || combined.contains("/.volta/")
    {
        return AgentInstallChannel::Npm;
    }
    if combined.contains("/applications/")
        || combined.contains(".app/contents/")
        || combined.contains("/resources/app/bin/")
        || (!agent.is_cli_centric()
            && (combined.starts_with("/usr/bin/")
                || combined.starts_with("/opt/")
                || combined.contains("/appdata/local/programs/")))
    {
        return AgentInstallChannel::SystemApp;
    }
    if combined.contains("/.codex/packages/standalone/")
        || combined.contains("/programs/openai/codex/")
        || combined.contains("/.local/share/claude/")
        || combined.contains("/.opencode/bin/")
        || combined.contains("/.kimi-code/bin/")
        || combined.contains("/.local/bin/")
        || combined.contains("/appdata/local/omp/")
    {
        return AgentInstallChannel::NativeStandalone;
    }

    AgentInstallChannel::Unknown
}

fn detect_desktop_app_bundle(paths: &PreenPaths, agent: ManagedAgentId, os: HostOs) -> bool {
    let home = &paths.home_dir;
    let allow_sys = !paths.is_sandboxed();
    match os {
        HostOs::MacOs => {
            let app_names: &[&str] = match agent {
                ManagedAgentId::Cursor => &["Cursor.app"],
                ManagedAgentId::Windsurf => &["Windsurf.app"],
                ManagedAgentId::ClaudeDesktop => &["Claude.app"],
                ManagedAgentId::Trae => &["Trae.app", "Trae CN.app"],
                ManagedAgentId::Zed => &["Zed.app", "Zed Preview.app"],
                ManagedAgentId::VsCode => &[
                    "Visual Studio Code.app",
                    "Visual Studio Code - Insiders.app",
                ],
                ManagedAgentId::Antigravity => &["Antigravity.app"],
                ManagedAgentId::KiroCli => &["Kiro.app"],
                ManagedAgentId::OpenClaw => &["OpenClaw.app"],
                _ => &[],
            };
            for app in app_names {
                if home.join("Applications").join(app).exists() {
                    return true;
                }
                if allow_sys && Path::new("/Applications").join(app).exists() {
                    return true;
                }
            }
        }
        HostOs::Linux => {
            let home_candidates: &[&str] = match agent {
                ManagedAgentId::Zed => &[
                    ".local/zed.app/libexec/zed-editor",
                    ".local/zed.app/bin/zed",
                ],
                _ => &[],
            };
            if home_candidates.iter().any(|r| home.join(r).exists()) {
                return true;
            }

            let flatpak_ids: &[&str] = match agent {
                ManagedAgentId::VsCode => &["com.visualstudio.code", "com.visualstudio.code-oss"],
                ManagedAgentId::Zed => &["dev.zed.Zed"],
                ManagedAgentId::Cursor => &["com.cursor.Cursor"],
                _ => &[],
            };
            for fp in flatpak_ids {
                if home.join(".local/share/flatpak/app").join(fp).exists() {
                    return true;
                }
                if allow_sys && Path::new("/var/lib/flatpak/app").join(fp).exists() {
                    return true;
                }
            }

            if allow_sys {
                let sys_candidates: &[&str] = match agent {
                    ManagedAgentId::Cursor => &[
                        "/opt/Cursor/cursor",
                        "/opt/cursor/cursor",
                        "/usr/share/cursor/cursor",
                    ],
                    ManagedAgentId::Windsurf => {
                        &["/usr/share/windsurf/windsurf", "/opt/Windsurf/windsurf"]
                    }
                    ManagedAgentId::ClaudeDesktop => &[
                        "/opt/Claude/claude-desktop",
                        "/usr/lib/claude-desktop/claude-desktop",
                    ],
                    ManagedAgentId::Antigravity => &[
                        "/usr/share/antigravity/antigravity",
                        "/opt/Antigravity/antigravity",
                    ],
                    ManagedAgentId::Trae => &["/opt/Trae/trae", "/usr/share/trae/trae"],
                    ManagedAgentId::Zed => &["/usr/lib/zed/zed-editor", "/usr/libexec/zed-editor"],
                    ManagedAgentId::VsCode => &[
                        "/usr/share/code/code",
                        "/usr/share/code-insiders/code-insiders",
                        "/opt/visual-studio-code/code",
                    ],
                    ManagedAgentId::KiroCli => &["/opt/Kiro/kiro", "/usr/share/kiro/kiro"],
                    _ => &[],
                };
                if sys_candidates.iter().any(|p| Path::new(p).exists()) {
                    return true;
                }
            }

            // Support AppImage / custom desktop bundles registered via `.desktop` files whose
            // `Exec=` target binary actually exists on disk.
            let desktop_files: &[&str] = match agent {
                ManagedAgentId::Cursor => &["cursor.desktop", "Cursor.desktop"],
                ManagedAgentId::Windsurf => &["windsurf.desktop"],
                ManagedAgentId::ClaudeDesktop => &["claude-desktop.desktop"],
                ManagedAgentId::Antigravity => &["antigravity.desktop"],
                ManagedAgentId::Trae => &["trae.desktop"],
                ManagedAgentId::Zed => &["dev.zed.Zed.desktop", "zed.desktop"],
                ManagedAgentId::VsCode => &["code.desktop", "code-insiders.desktop"],
                ManagedAgentId::KiroCli => &["kiro.desktop"],
                _ => &[],
            };
            if !desktop_files.is_empty() {
                let mut app_dirs = vec![home.join(".local/share/applications")];
                if allow_sys {
                    app_dirs.push(PathBuf::from("/usr/share/applications"));
                }
                for dir in app_dirs {
                    for df in desktop_files {
                        if desktop_entry_points_to_existing_binary(paths, &dir.join(df)) {
                            return true;
                        }
                    }
                }
            }
        }
        HostOs::Windows => {
            let rels: &[&str] = match agent {
                ManagedAgentId::Cursor => &["AppData/Local/Programs/cursor/Cursor.exe"],
                ManagedAgentId::Windsurf => &["AppData/Local/Programs/Windsurf/Windsurf.exe"],
                ManagedAgentId::ClaudeDesktop => &["AppData/Local/AnthropicClaude/claude.exe"],
                ManagedAgentId::Trae => &[
                    "AppData/Local/Programs/Trae/Trae.exe",
                    "AppData/Local/Programs/Trae CN/Trae CN.exe",
                ],
                ManagedAgentId::Zed => &["AppData/Local/Programs/Zed/Zed.exe"],
                ManagedAgentId::VsCode => &[
                    "AppData/Local/Programs/Microsoft VS Code/Code.exe",
                    "AppData/Local/Programs/Microsoft VS Code Insiders/Code - Insiders.exe",
                ],
                ManagedAgentId::Antigravity => {
                    &["AppData/Local/Programs/Antigravity/Antigravity.exe"]
                }
                ManagedAgentId::KiroCli => &["AppData/Local/Programs/Kiro/Kiro.exe"],
                _ => &[],
            };
            if rels.iter().any(|r| home.join(r).exists()) {
                return true;
            }
            if agent == ManagedAgentId::ClaudeDesktop
                && let Ok(rd) = fs::read_dir(home.join("AppData/Local/Packages"))
                && rd.flatten().any(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with("Claude_"))
                })
            {
                return true;
            }
            if allow_sys {
                let sys_win: &[&str] = match agent {
                    ManagedAgentId::Cursor => &[r"C:\Program Files\cursor\Cursor.exe"],
                    ManagedAgentId::Windsurf => &[r"C:\Program Files\Windsurf\Windsurf.exe"],
                    ManagedAgentId::Trae => &[r"C:\Program Files\Trae\Trae.exe"],
                    ManagedAgentId::Zed => &[r"C:\Program Files\Zed\Zed.exe"],
                    ManagedAgentId::VsCode => &[
                        r"C:\Program Files\Microsoft VS Code\Code.exe",
                        r"C:\Program Files\Microsoft VS Code Insiders\Code - Insiders.exe",
                    ],
                    ManagedAgentId::Antigravity => {
                        &[r"C:\Program Files\Antigravity\Antigravity.exe"]
                    }
                    ManagedAgentId::KiroCli => &[r"C:\Program Files\Kiro\Kiro.exe"],
                    _ => &[],
                };
                if sys_win.iter().any(|p| Path::new(p).exists()) {
                    return true;
                }
            }
        }
    }
    false
}

fn desktop_entry_points_to_existing_binary(paths: &PreenPaths, desktop_file: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(desktop_file) else {
        return false;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("Exec=") else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        let exe_tok = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split('"').next().unwrap_or("")
        } else {
            rest.split_whitespace().next().unwrap_or("")
        };
        if exe_tok.is_empty() {
            continue;
        }
        let exe_path = Path::new(exe_tok);
        if exe_path.is_absolute() {
            if exe_path.is_file() {
                return true;
            }
        } else if has_executable_command(paths, exe_tok) {
            return true;
        }
    }
    false
}

/// Fast zero-subprocess check verifying whether `agent` has an executable CLI binary or installed
/// desktop application bundle on the host (ignoring residual config/cache directories).
pub fn is_managed_agent_binary_or_app_present(paths: &PreenPaths, agent: ManagedAgentId) -> bool {
    is_managed_agent_binary_or_app_present_for_os(paths, agent, HostOs::current())
}

pub fn is_managed_agent_binary_or_app_present_for_os(
    paths: &PreenPaths,
    agent: ManagedAgentId,
    os: HostOs,
) -> bool {
    let bin_dirs = collect_candidate_bin_dirs_for_os(paths, os);
    !discover_agent_binaries(agent, &bin_dirs, os).is_empty()
        || detect_desktop_app_bundle(paths, agent, os)
}

/// Fast zero-subprocess check verifying whether an arbitrary CLI binary (`cmd_name`) exists in any
/// candidate executable directory (`PATH` + user shims like `~/.local/bin`, `~/.bun/bin`, `fnm`, `nvm`, etc.).
pub fn has_executable_command(paths: &PreenPaths, cmd_name: &str) -> bool {
    has_executable_command_for_os(paths, cmd_name, HostOs::current())
}

pub fn has_executable_command_for_os(paths: &PreenPaths, cmd_name: &str, os: HostOs) -> bool {
    let bin_dirs = collect_candidate_bin_dirs_for_os(paths, os);
    for dir in &bin_dirs {
        for candidate in platform_executable_candidates_for_os(dir, cmd_name, os) {
            if is_executable_file_for_os(&candidate, os) {
                return true;
            }
        }
    }
    false
}

/// Probes `<binary> --version` with a strict wall-clock timeout and extracts a clean version token.
pub fn probe_binary_version(
    paths: &PreenPaths,
    binary: &Path,
    timeout: Duration,
) -> Option<String> {
    let augmented = build_augmented_path_env(paths, binary.parent());
    let mut cmd = Command::new(binary);
    crate::platform::configure_hidden_process(&mut cmd);
    let mut child = cmd
        .arg("--version")
        .env("PATH", augmented)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let out_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stdout_pipe {
            let _ = s.take(4096).read_to_end(&mut buf);
        }
        buf
    });
    let err_reader = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stderr_pipe {
            let _ = s.take(4096).read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                return None;
            }
        }
    }

    let out_bytes = out_reader.join().unwrap_or_default();
    let err_bytes = err_reader.join().unwrap_or_default();
    let text = if !out_bytes.is_empty() {
        String::from_utf8_lossy(&out_bytes).into_owned()
    } else {
        String::from_utf8_lossy(&err_bytes).into_owned()
    };

    extract_version_token(&text)
}

pub fn extract_version_token(raw: &str) -> Option<String> {
    for line in raw.lines().take(5) {
        for raw_tok in line.split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '/' | ':' | '=' | '@' | '(' | ')' | '[' | ']' | ',' | ';' | '"'
                )
        }) {
            let trimmed = raw_tok.trim().trim_start_matches('v');
            let core: String = trimmed
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
                .collect();
            let mut parts = core.split('.');
            if let (Some(maj), Some(min)) = (parts.next(), parts.next())
                && !maj.is_empty()
                && maj.chars().all(|c| c.is_ascii_digit())
                && !min.is_empty()
                && min.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                return Some(core);
            }
        }
    }
    None
}

// ============================================================================
// User Directory & Disjoint Categorized Storage Inspection
// ============================================================================

struct ChildRule {
    rel: &'static str,
    label_zh: &'static str,
    label_en: &'static str,
    category: AgentDataCategory,
}

fn inspect_agent_data_paths_for_os(
    paths: &PreenPaths,
    agent: ManagedAgentId,
    os: HostOs,
) -> (Vec<PathBuf>, Vec<AgentDataPathInfo>) {
    let home = &paths.home_dir;
    let xdg_cfg = if os == HostOs::Linux {
        paths.xdg_config_dir()
    } else {
        home.join(".config")
    };
    let xdg_data = home.join(".local/share");
    let xdg_state = home.join(".local/state");
    let xdg_cache = home.join(".cache");

    let mut roots = Vec::new();
    let mut entries = Vec::new();

    match agent {
        ManagedAgentId::ClaudeCode => {
            let root = home.join(".claude");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "Claude 配置与规则目录",
                "Claude Config & Rules",
                &[
                    ChildRule {
                        rel: "cache",
                        label_zh: "Claude 缓存",
                        label_en: "Claude Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "logs",
                        label_zh: "Claude 运行日志",
                        label_en: "Claude Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "debug",
                        label_zh: "Claude 调试日志",
                        label_en: "Claude Debug Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "statsig",
                        label_zh: "遥测实验缓存",
                        label_en: "Telemetry Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "projects",
                        label_zh: "项目对话与会话历史",
                        label_en: "Project Transcripts & Sessions",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "todos",
                        label_zh: "会话任务列表记录",
                        label_en: "Session Todo History",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "local",
                        label_zh: "旧版内置运行时",
                        label_en: "Legacy Local Runtime",
                        category: AgentDataCategory::RuntimePackages,
                    },
                ],
            );
            let claude_json = home.join(".claude.json");
            roots.push(claude_json.clone());
            push_standalone_entry(
                &mut entries,
                claude_json,
                "全局状态与 MCP 配置 (.claude.json)",
                "Global State & MCP (.claude.json)",
                AgentDataCategory::ConfigAndAuth,
                true,
                false,
            );
            let share_claude = xdg_data.join("claude");
            if share_claude.exists() {
                roots.push(share_claude.clone());
                push_standalone_entry(
                    &mut entries,
                    share_claude,
                    "原生安装版本包目录",
                    "Native Installer Versions",
                    AgentDataCategory::RuntimePackages,
                    false,
                    false,
                );
            }
        }
        ManagedAgentId::Codex => {
            let root = home.join(".codex");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "Codex 配置与凭证",
                "Codex Config & Auth",
                &[
                    ChildRule {
                        rel: "cache",
                        label_zh: "Codex 缓存",
                        label_en: "Codex Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "log",
                        label_zh: "Codex 日志目录",
                        label_en: "Codex Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "logs_2.sqlite",
                        label_zh: "Codex 日志数据库",
                        label_en: "Codex Log SQLite",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "logs_2.sqlite-wal",
                        label_zh: "Codex 日志 WAL",
                        label_en: "Codex Log SQLite WAL",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "logs_2.sqlite-shm",
                        label_zh: "Codex 日志 SHM",
                        label_en: "Codex Log SQLite SHM",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "models_cache.json",
                        label_zh: "模型列表缓存",
                        label_en: "Models Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "generated_images",
                        label_zh: "生成图像缓存",
                        label_en: "Generated Images Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "shell_snapshots",
                        label_zh: "Shell 环境快照缓存",
                        label_en: "Shell Snapshots Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "tui-thread-reference-capabilities",
                        label_zh: "TUI 线程能力缓存",
                        label_en: "TUI Thread Capability Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "history.jsonl",
                        label_zh: "命令与会话历史 (history.jsonl)",
                        label_en: "Session History (history.jsonl)",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "session_index.jsonl",
                        label_zh: "会话索引 (session_index.jsonl)",
                        label_en: "Session Index (session_index.jsonl)",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "sessions",
                        label_zh: "会话存档目录",
                        label_en: "Session Archives",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "thread_history_1.sqlite",
                        label_zh: "分页线程历史数据库",
                        label_en: "Thread History SQLite",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "thread_history_1.sqlite-wal",
                        label_zh: "分页线程历史 WAL",
                        label_en: "Thread History SQLite WAL",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "thread_history_1.sqlite-shm",
                        label_zh: "分页线程历史 SHM",
                        label_en: "Thread History SQLite SHM",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "turn_metadata_1.sqlite",
                        label_zh: "轮次元数据数据库",
                        label_en: "Turn Metadata SQLite",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "turn_metadata_1.sqlite-wal",
                        label_zh: "轮次元数据 WAL",
                        label_en: "Turn Metadata SQLite WAL",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "turn_metadata_1.sqlite-shm",
                        label_zh: "轮次元数据 SHM",
                        label_en: "Turn Metadata SQLite SHM",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "state_5.sqlite",
                        label_zh: "运行时状态数据库",
                        label_en: "Runtime State SQLite",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "state_5.sqlite-wal",
                        label_zh: "运行时状态 WAL",
                        label_en: "Runtime State SQLite WAL",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "state_5.sqlite-shm",
                        label_zh: "运行时状态 SHM",
                        label_en: "Runtime State SQLite SHM",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "queue_1.sqlite",
                        label_zh: "会话队列数据库",
                        label_en: "Session Queue SQLite",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "memories_1.sqlite",
                        label_zh: "会话记忆数据库",
                        label_en: "Memories SQLite",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "goals_1.sqlite",
                        label_zh: "目标状态数据库",
                        label_en: "Goals SQLite",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "packages",
                        label_zh: "独立版运行时包 (packages)",
                        label_en: "Standalone Runtime Packages",
                        category: AgentDataCategory::RuntimePackages,
                    },
                ],
            );
        }
        ManagedAgentId::GeminiCli => {
            // Note: `~/.gemini` is shared with Google Antigravity (`~/.gemini/antigravity`,
            // `~/.gemini/antigravity-cli`, and `~/.gemini/config`). Enumerate ONLY Gemini CLI's
            // own entries so Antigravity data is never misattributed to Gemini CLI or touched
            // when cleaning Gemini CLI residual files!
            let gemini_parent = paths
                .env_override("GEMINI_CLI_HOME")
                .map(|h| PathBuf::from(h).join(".gemini"))
                .unwrap_or_else(|| home.join(".gemini"));
            inspect_gemini_cli_isolated(&gemini_parent, &mut roots, &mut entries);
        }
        ManagedAgentId::OpenCode => {
            let cfg_dir = xdg_cfg.join("opencode");
            roots.push(cfg_dir.clone());
            push_standalone_entry(
                &mut entries,
                cfg_dir,
                "OpenCode 配置与插件目录",
                "OpenCode Config & Plugins",
                AgentDataCategory::ConfigAndAuth,
                true,
                true,
            );
            let data_root = xdg_data.join("opencode");
            if data_root.exists() {
                roots.push(data_root.clone());
                push_partitioned_root(
                    &mut entries,
                    &data_root,
                    "OpenCode 数据目录",
                    "OpenCode Data",
                    &[
                        ChildRule {
                            rel: "log",
                            label_zh: "OpenCode 服务日志",
                            label_en: "OpenCode Service Logs",
                            category: AgentDataCategory::CacheAndLogs,
                        },
                        ChildRule {
                            rel: "opencode.db",
                            label_zh: "OpenCode 会话数据库",
                            label_en: "OpenCode Session DB",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "storage",
                            label_zh: "OpenCode 会话存储",
                            label_en: "OpenCode Session Storage",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                    ],
                );
            }
            for (extra, zh, en, cat, cleanable) in [
                (
                    xdg_state.join("opencode"),
                    "OpenCode 后台服务状态",
                    "OpenCode Daemon State",
                    AgentDataCategory::CacheAndLogs,
                    true,
                ),
                (
                    xdg_cache.join("opencode"),
                    "OpenCode 缓存目录",
                    "OpenCode Cache",
                    AgentDataCategory::CacheAndLogs,
                    true,
                ),
                (
                    home.join(".opencode"),
                    "OpenCode 独立运行时目录",
                    "OpenCode Standalone Runtime",
                    AgentDataCategory::RuntimePackages,
                    false,
                ),
            ] {
                if extra.exists() {
                    roots.push(extra.clone());
                    push_standalone_entry(&mut entries, extra, zh, en, cat, cleanable, false);
                }
            }
        }
        ManagedAgentId::Pi => {
            let root = home.join(".pi");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "Pi 模型与代理配置 (~/.pi)",
                "Pi Models & Agent Config (~/.pi)",
                &[
                    ChildRule {
                        rel: "agent/cache",
                        label_zh: "Pi 缓存目录",
                        label_en: "Pi Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "agent/logs",
                        label_zh: "Pi 运行日志",
                        label_en: "Pi Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "agent/sessions",
                        label_zh: "Pi 历史会话存档",
                        label_en: "Pi Session Transcripts",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                ],
            );
        }
        ManagedAgentId::Omp => {
            let root = home.join(".omp");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "OMP 配置与身份目录 (~/.omp)",
                "OMP Config & Profiles (~/.omp)",
                &[
                    ChildRule {
                        rel: "cache",
                        label_zh: "OMP 缓存目录",
                        label_en: "OMP Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "agent/cache",
                        label_zh: "OMP Agent 缓存目录",
                        label_en: "OMP Agent Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "logs",
                        label_zh: "OMP 运行日志",
                        label_en: "OMP Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "debug",
                        label_zh: "OMP 调试快照",
                        label_en: "OMP Debug Captures",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "gpu_cache.json",
                        label_zh: "GPU 渲染缓存",
                        label_en: "GPU Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "models.db",
                        label_zh: "模型目录缓存库 (models.db)",
                        label_en: "Model Catalog Cache (models.db)",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "agent/models.db",
                        label_zh: "OMP Agent 模型目录缓存库",
                        label_en: "OMP Agent Model Catalog Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "history.db",
                        label_zh: "OMP 会话历史库 (history.db)",
                        label_en: "OMP History DB",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "agent/history.db",
                        label_zh: "OMP Agent 会话历史库",
                        label_en: "OMP Agent History DB",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "agent/sessions",
                        label_zh: "OMP 会话归档目录",
                        label_en: "OMP Session Transcripts",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "agent/transcripts.db",
                        label_zh: "OMP 会话记录库 (transcripts.db)",
                        label_en: "OMP Transcripts DB",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "agent/transcripts.db-wal",
                        label_zh: "会话记录库 WAL 日志",
                        label_en: "Transcripts WAL Journal",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "agent/transcripts.db-shm",
                        label_zh: "会话记录库共享内存索引",
                        label_en: "Transcripts SHM Index",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "stats.db",
                        label_zh: "OMP 用量统计库 (stats.db)",
                        label_en: "OMP Usage Stats DB",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "stats.db-wal",
                        label_zh: "统计库 WAL 日志",
                        label_en: "Stats WAL Journal",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "stats.db-shm",
                        label_zh: "统计库共享内存索引",
                        label_en: "Stats SHM Index",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "autoqa.db",
                        label_zh: "AutoQA 记录库",
                        label_en: "AutoQA DB",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                    ChildRule {
                        rel: "natives",
                        label_zh: "OMP 原生内核组件",
                        label_en: "OMP Native Runtime",
                        category: AgentDataCategory::RuntimePackages,
                    },
                    ChildRule {
                        rel: "plugins",
                        label_zh: "OMP 已安装插件",
                        label_en: "OMP Installed Plugins",
                        category: AgentDataCategory::RuntimePackages,
                    },
                ],
            );
            for (xdg_omp, zh, en) in [
                (xdg_data.join("omp"), "XDG 数据目录", "XDG Data (omp)"),
                (xdg_state.join("omp"), "XDG 状态目录", "XDG State (omp)"),
                (xdg_cache.join("omp"), "XDG 缓存目录", "XDG Cache (omp)"),
            ] {
                if xdg_omp.exists() {
                    roots.push(xdg_omp.clone());
                    push_standalone_entry(
                        &mut entries,
                        xdg_omp,
                        zh,
                        en,
                        AgentDataCategory::CacheAndLogs,
                        true,
                        false,
                    );
                }
            }
        }
        ManagedAgentId::OpenClaw => {
            let root = home.join(".openclaw");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "OpenClaw 网关配置与状态 (~/.openclaw)",
                "OpenClaw Gateway Config & State",
                &[
                    ChildRule {
                        rel: "logs",
                        label_zh: "OpenClaw 运行日志",
                        label_en: "OpenClaw Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "session-sqlite-migration-runs",
                        label_zh: "会话迁移临时快照",
                        label_en: "Session Migration Snapshots",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "openclaw.json.pre-update",
                        label_zh: "升级前配置备份",
                        label_en: "Pre-Update Config Backup",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "node-runtime",
                        label_zh: "内置 Node 运行时",
                        label_en: "Bundled Node Runtime",
                        category: AgentDataCategory::RuntimePackages,
                    },
                    ChildRule {
                        rel: "workspace",
                        label_zh: "OpenClaw 代理工作区 (保护)",
                        label_en: "OpenClaw Workspaces (Protected)",
                        category: AgentDataCategory::WorkspaceData,
                    },
                ],
            );
            let captures = home.join(".openclaw.update-captures");
            if captures.exists() {
                roots.push(captures.clone());
                push_standalone_entry(
                    &mut entries,
                    captures,
                    "升级恢复快照 (.openclaw.update-captures)",
                    "Update Recovery Captures",
                    AgentDataCategory::CacheAndLogs,
                    true,
                    false,
                );
            }
            let legacy = home.join(".clawdbot");
            if legacy.exists() {
                roots.push(legacy.clone());
                push_standalone_entry(
                    &mut entries,
                    legacy,
                    "旧版 Clawdbot 残留目录",
                    "Legacy Clawdbot Directory",
                    AgentDataCategory::ConfigAndAuth,
                    true,
                    false,
                );
            }
            // Cross-platform orphaned daemon service definitions (Linux systemd, macOS LaunchAgent)
            let daemon_artifacts: Vec<(PathBuf, &'static str, &'static str)> = match os {
                HostOs::Linux => vec![
                    (
                        xdg_cfg.join("systemd/user/openclaw-gateway.service"),
                        "OpenClaw systemd 用户服务单元",
                        "OpenClaw systemd User Unit",
                    ),
                    (
                        xdg_cfg.join("systemd/user/clawdbot-gateway.service"),
                        "旧版 Clawdbot systemd 服务单元",
                        "Legacy Clawdbot systemd Unit",
                    ),
                ],
                HostOs::MacOs => vec![(
                    home.join("Library/LaunchAgents/ai.openclaw.gateway.plist"),
                    "OpenClaw macOS LaunchAgent 守护配置",
                    "OpenClaw macOS LaunchAgent Plist",
                )],
                HostOs::Windows => Vec::new(),
            };
            for (unit_path, zh, en) in daemon_artifacts {
                if unit_path.exists() {
                    roots.push(unit_path.clone());
                    push_standalone_entry(
                        &mut entries,
                        unit_path,
                        zh,
                        en,
                        AgentDataCategory::ConfigAndAuth,
                        true,
                        false,
                    );
                }
            }
        }
        ManagedAgentId::QwenCode => {
            let root = home.join(".qwen");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "Qwen Code 配置目录 (~/.qwen)",
                "Qwen Code Config (~/.qwen)",
                &[
                    ChildRule {
                        rel: "tmp",
                        label_zh: "Qwen 临时缓存",
                        label_en: "Qwen Temp Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "logs",
                        label_zh: "Qwen 运行日志",
                        label_en: "Qwen Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "history",
                        label_zh: "Qwen 对话历史",
                        label_en: "Qwen Conversation History",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                ],
            );
        }
        ManagedAgentId::Goose => {
            if os == HostOs::Windows {
                let win_roaming = home.join("AppData/Roaming/Block/goose");
                roots.push(win_roaming.clone());
                push_partitioned_root(
                    &mut entries,
                    &win_roaming,
                    "Goose Windows 配置与数据 (%APPDATA%\\Block\\goose)",
                    "Goose Windows Config & Data",
                    &[
                        ChildRule {
                            rel: "logs",
                            label_zh: "Goose 运行日志",
                            label_en: "Goose Logs",
                            category: AgentDataCategory::CacheAndLogs,
                        },
                        ChildRule {
                            rel: "data/logs",
                            label_zh: "Goose 数据日志",
                            label_en: "Goose Data Logs",
                            category: AgentDataCategory::CacheAndLogs,
                        },
                        ChildRule {
                            rel: "sessions",
                            label_zh: "Goose 会话历史",
                            label_en: "Goose Sessions",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "data/sessions",
                            label_zh: "Goose 会话记录",
                            label_en: "Goose Session Records",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                    ],
                );
                let win_local = home.join("AppData/Local/Block/goose");
                if win_local.exists() {
                    roots.push(win_local.clone());
                    push_standalone_entry(
                        &mut entries,
                        win_local,
                        "Goose Windows 本地缓存",
                        "Goose Windows Local Cache",
                        AgentDataCategory::CacheAndLogs,
                        true,
                        false,
                    );
                }
                let xdg_fallback = xdg_cfg.join("goose");
                if xdg_fallback.exists() {
                    roots.push(xdg_fallback.clone());
                    push_standalone_entry(
                        &mut entries,
                        xdg_fallback,
                        "Goose XDG 配置目录",
                        "Goose XDG Config",
                        AgentDataCategory::ConfigAndAuth,
                        true,
                        false,
                    );
                }
            } else {
                let cfg = xdg_cfg.join("goose");
                roots.push(cfg.clone());
                push_standalone_entry(
                    &mut entries,
                    cfg,
                    "Goose 配置文件目录",
                    "Goose Config Directory",
                    AgentDataCategory::ConfigAndAuth,
                    true,
                    true,
                );
                let share = xdg_data.join("goose");
                if share.exists() {
                    roots.push(share.clone());
                    push_partitioned_root(
                        &mut entries,
                        &share,
                        "Goose 本地数据目录",
                        "Goose Local Data",
                        &[
                            ChildRule {
                                rel: "logs",
                                label_zh: "Goose 运行日志",
                                label_en: "Goose Logs",
                                category: AgentDataCategory::CacheAndLogs,
                            },
                            ChildRule {
                                rel: "sessions",
                                label_zh: "Goose 会话历史",
                                label_en: "Goose Sessions",
                                category: AgentDataCategory::HistoryAndSessions,
                            },
                        ],
                    );
                }
                if os == HostOs::MacOs {
                    for (mac_extra, zh, en, cat) in [
                        (
                            home.join("Library/Application Support/Block.goose"),
                            "Goose macOS 桌面应用数据",
                            "Goose macOS Desktop Data",
                            AgentDataCategory::ConfigAndAuth,
                        ),
                        (
                            home.join("Library/Caches/Block.goose"),
                            "Goose macOS 缓存",
                            "Goose macOS Cache",
                            AgentDataCategory::CacheAndLogs,
                        ),
                    ] {
                        if mac_extra.exists() {
                            roots.push(mac_extra.clone());
                            push_standalone_entry(
                                &mut entries,
                                mac_extra,
                                zh,
                                en,
                                cat,
                                true,
                                false,
                            );
                        }
                    }
                }
            }
        }
        ManagedAgentId::Aider => {
            let conf = home.join(".aider.conf.yml");
            roots.push(conf.clone());
            push_standalone_entry(
                &mut entries,
                conf,
                "Aider 全局配置文件",
                "Aider Global Config",
                AgentDataCategory::ConfigAndAuth,
                true,
                true,
            );
            let dir = home.join(".aider");
            if dir.exists() {
                roots.push(dir.clone());
                push_standalone_entry(
                    &mut entries,
                    dir,
                    "Aider 缓存与模型元数据",
                    "Aider Cache & Model Metadata",
                    AgentDataCategory::CacheAndLogs,
                    true,
                    false,
                );
            }
        }
        ManagedAgentId::Droid => {
            let root = home.join(".factory");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "Factory Droid 配置目录 (~/.factory)",
                "Factory Droid Config (~/.factory)",
                &[
                    ChildRule {
                        rel: "logs",
                        label_zh: "Droid 日志",
                        label_en: "Droid Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "cache",
                        label_zh: "Droid 缓存",
                        label_en: "Droid Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "sessions",
                        label_zh: "Droid 会话记录",
                        label_en: "Droid Sessions",
                        category: AgentDataCategory::HistoryAndSessions,
                    },
                ],
            );
        }
        ManagedAgentId::Amp => {
            for (dir, zh, en, cat) in [
                (
                    xdg_cfg.join("amp"),
                    "Amp 配置目录",
                    "Amp Config",
                    AgentDataCategory::ConfigAndAuth,
                ),
                (
                    xdg_data.join("amp"),
                    "Amp 会话数据",
                    "Amp Data & Sessions",
                    AgentDataCategory::HistoryAndSessions,
                ),
                (
                    xdg_cache.join("amp"),
                    "Amp 缓存目录",
                    "Amp Cache",
                    AgentDataCategory::CacheAndLogs,
                ),
            ] {
                let always = cat == AgentDataCategory::ConfigAndAuth;
                if always || dir.exists() {
                    roots.push(dir.clone());
                    push_standalone_entry(&mut entries, dir, zh, en, cat, true, always);
                }
            }
        }
        ManagedAgentId::Crush => {
            for (dir, zh, en, cat) in [
                (
                    xdg_cfg.join("crush"),
                    "Crush 配置目录",
                    "Crush Config",
                    AgentDataCategory::ConfigAndAuth,
                ),
                (
                    xdg_data.join("crush"),
                    "Crush 数据目录",
                    "Crush Data",
                    AgentDataCategory::HistoryAndSessions,
                ),
            ] {
                let always = cat == AgentDataCategory::ConfigAndAuth;
                if always || dir.exists() {
                    roots.push(dir.clone());
                    push_standalone_entry(&mut entries, dir, zh, en, cat, true, always);
                }
            }
        }
        ManagedAgentId::KiroCli => {
            let root = home.join(".kiro");
            roots.push(root.clone());
            push_partitioned_root(
                &mut entries,
                &root,
                "Kiro 用户配置目录 (~/.kiro)",
                "Kiro User Config (~/.kiro)",
                &[
                    ChildRule {
                        rel: "logs",
                        label_zh: "Kiro 日志",
                        label_en: "Kiro Logs",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                    ChildRule {
                        rel: "cache",
                        label_zh: "Kiro 缓存",
                        label_en: "Kiro Cache",
                        category: AgentDataCategory::CacheAndLogs,
                    },
                ],
            );
        }
        ManagedAgentId::KimiCli => {
            // Respect KIMI_CODE_HOME (Kimi Code CLI 2.11.1 default: `~/.kimi-code`).
            let default_root = home.join(".kimi-code");
            let custom_home = paths
                .env_override("KIMI_CODE_HOME")
                .map(PathBuf::from)
                .filter(|p| p != &default_root);
            inspect_kimi_cli_data(home, custom_home.as_deref(), &mut roots, &mut entries);
        }
        ManagedAgentId::Antigravity => {
            let agy_cli_root = home.join(".gemini/antigravity-cli");
            let agy_cfg_dir = home.join(".gemini/config");
            let agy_dir = home.join(".gemini/antigravity");
            let any_agy_gemini = agy_cli_root.exists() || agy_cfg_dir.exists() || agy_dir.exists();

            if agy_cli_root.exists() {
                roots.push(agy_cli_root.clone());
                push_partitioned_root(
                    &mut entries,
                    &agy_cli_root,
                    "Antigravity CLI 主目录 (~/.gemini/antigravity-cli)",
                    "Antigravity CLI Home (~/.gemini/antigravity-cli)",
                    &[
                        ChildRule {
                            rel: "cache",
                            label_zh: "Antigravity CLI 缓存",
                            label_en: "Antigravity CLI Cache",
                            category: AgentDataCategory::CacheAndLogs,
                        },
                        ChildRule {
                            rel: "log",
                            label_zh: "Antigravity CLI 运行日志",
                            label_en: "Antigravity CLI Logs",
                            category: AgentDataCategory::CacheAndLogs,
                        },
                        ChildRule {
                            rel: "crashes",
                            label_zh: "崩溃转储记录 (crashes)",
                            label_en: "Crash Dumps",
                            category: AgentDataCategory::CacheAndLogs,
                        },
                        ChildRule {
                            rel: "conversations",
                            label_zh: "对话存档目录 (conversations)",
                            label_en: "Conversations Archive",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "conversation_summaries.db",
                            label_zh: "会话摘要数据库",
                            label_en: "Conversation Summaries DB",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "conversation_summaries.db-wal",
                            label_zh: "会话摘要 WAL 日志",
                            label_en: "Summaries DB WAL",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "conversation_summaries.db-shm",
                            label_zh: "会话摘要 SHM 索引",
                            label_en: "Summaries DB SHM",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "history.jsonl",
                            label_zh: "命令历史 (history.jsonl)",
                            label_en: "Command History (history.jsonl)",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "jetbox_summaries_proto.pb",
                            label_zh: "会话索引快照",
                            label_en: "Session Summaries Proto",
                            category: AgentDataCategory::HistoryAndSessions,
                        },
                        ChildRule {
                            rel: "bin",
                            label_zh: "内置工具二进制 (bin)",
                            label_en: "Bundled Binaries",
                            category: AgentDataCategory::RuntimePackages,
                        },
                        ChildRule {
                            rel: "builtin",
                            label_zh: "内置扩展与资源 (builtin)",
                            label_en: "Builtin Extensions",
                            category: AgentDataCategory::RuntimePackages,
                        },
                        ChildRule {
                            rel: "brain",
                            label_zh: "代理记忆与任务产区 (brain，受保护)",
                            label_en: "Agent Brain & Artifacts (Protected)",
                            category: AgentDataCategory::WorkspaceData,
                        },
                        ChildRule {
                            rel: "knowledge",
                            label_zh: "本地知识库 (knowledge，受保护)",
                            label_en: "Knowledge Base (Protected)",
                            category: AgentDataCategory::WorkspaceData,
                        },
                    ],
                );
            }
            if agy_cfg_dir.exists() {
                roots.push(agy_cfg_dir.clone());
                push_standalone_entry(
                    &mut entries,
                    agy_cfg_dir,
                    "Antigravity 统一配置 (~/.gemini/config)",
                    "Antigravity Unified Config (~/.gemini/config)",
                    AgentDataCategory::ConfigAndAuth,
                    true,
                    false,
                );
            }
            if agy_dir.exists() || !any_agy_gemini {
                roots.push(agy_dir.clone());
                push_standalone_entry(
                    &mut entries,
                    agy_dir,
                    "Antigravity 技能与 MCP 目录 (~/.gemini/antigravity)",
                    "Antigravity Skills & MCP (~/.gemini/antigravity)",
                    AgentDataCategory::ConfigAndAuth,
                    true,
                    !any_agy_gemini,
                );
            }
            push_os_desktop_ide_dirs(
                paths,
                os,
                "Antigravity",
                "antigravity",
                "Antigravity 桌面配置",
                "Antigravity App Data",
                false,
                &mut roots,
                &mut entries,
            );
        }
        ManagedAgentId::Cursor => {
            let dot = home.join(".cursor");
            roots.push(dot.clone());
            push_standalone_entry(
                &mut entries,
                dot,
                "Cursor Agent 配置与 Skills (~/.cursor)",
                "Cursor Agent Config & Skills (~/.cursor)",
                AgentDataCategory::ConfigAndAuth,
                true,
                true,
            );
            push_os_desktop_ide_dirs(
                paths,
                os,
                "Cursor",
                "cursor",
                "Cursor 编辑器用户数据",
                "Cursor Editor Data",
                false,
                &mut roots,
                &mut entries,
            );
        }
        ManagedAgentId::Windsurf => {
            let dot = home.join(".codeium/windsurf");
            roots.push(dot.clone());
            push_standalone_entry(
                &mut entries,
                dot,
                "Windsurf Agent 配置目录",
                "Windsurf Agent Config",
                AgentDataCategory::ConfigAndAuth,
                true,
                true,
            );
            push_os_desktop_ide_dirs(
                paths,
                os,
                "Windsurf",
                "windsurf",
                "Windsurf 编辑器数据",
                "Windsurf Editor Data",
                false,
                &mut roots,
                &mut entries,
            );
        }
        ManagedAgentId::ClaudeDesktop => {
            push_os_desktop_ide_dirs(
                paths,
                os,
                "Claude",
                "claude",
                "Claude Desktop 配置目录",
                "Claude Desktop App Data",
                true,
                &mut roots,
                &mut entries,
            );
        }
        ManagedAgentId::Trae => {
            let dot = home.join(".trae");
            if dot.exists() {
                roots.push(dot.clone());
                push_standalone_entry(
                    &mut entries,
                    dot,
                    "Trae Agent 目录 (~/.trae)",
                    "Trae Agent Directory (~/.trae)",
                    AgentDataCategory::ConfigAndAuth,
                    true,
                    false,
                );
            }
            push_os_desktop_ide_dirs(
                paths,
                os,
                "Trae",
                "trae",
                "Trae 编辑器数据",
                "Trae Editor Data",
                true,
                &mut roots,
                &mut entries,
            );
        }
        ManagedAgentId::Zed => {
            let cfg = match os {
                HostOs::Windows => os_desktop_config_dir_for_os(paths, os, "Zed"),
                HostOs::MacOs | HostOs::Linux => xdg_cfg.join("zed"),
            };
            roots.push(cfg.clone());
            push_standalone_entry(
                &mut entries,
                cfg,
                "Zed 配置目录",
                "Zed Config Directory",
                AgentDataCategory::ConfigAndAuth,
                true,
                true,
            );
            match os {
                HostOs::MacOs => {
                    let app_sup = home.join("Library/Application Support/Zed");
                    if app_sup.exists() {
                        roots.push(app_sup.clone());
                        push_partitioned_root(
                            &mut entries,
                            &app_sup,
                            "Zed macOS 应用数据",
                            "Zed macOS Application Support",
                            &[
                                ChildRule {
                                    rel: "threads",
                                    label_zh: "Zed AI 对话线程库",
                                    label_en: "Zed Assistant Threads",
                                    category: AgentDataCategory::HistoryAndSessions,
                                },
                                ChildRule {
                                    rel: "conversations",
                                    label_zh: "Zed 历史会话",
                                    label_en: "Zed Conversations",
                                    category: AgentDataCategory::HistoryAndSessions,
                                },
                                ChildRule {
                                    rel: "extensions",
                                    label_zh: "Zed 已装扩展包",
                                    label_en: "Zed Installed Extensions",
                                    category: AgentDataCategory::RuntimePackages,
                                },
                            ],
                        );
                    }
                    for (mac_dir, zh, en) in [
                        (
                            home.join("Library/Logs/Zed"),
                            "Zed macOS 运行日志",
                            "Zed macOS Logs",
                        ),
                        (
                            home.join("Library/Caches/Zed"),
                            "Zed macOS 缓存",
                            "Zed macOS Cache",
                        ),
                    ] {
                        if mac_dir.exists() {
                            roots.push(mac_dir.clone());
                            push_standalone_entry(
                                &mut entries,
                                mac_dir,
                                zh,
                                en,
                                AgentDataCategory::CacheAndLogs,
                                true,
                                false,
                            );
                        }
                    }
                }
                HostOs::Windows => {
                    let local_zed = home.join("AppData/Local/Zed");
                    if local_zed.exists() {
                        roots.push(local_zed.clone());
                        push_partitioned_root(
                            &mut entries,
                            &local_zed,
                            "Zed Windows 本地数据",
                            "Zed Windows Local Data",
                            &[
                                ChildRule {
                                    rel: "logs",
                                    label_zh: "Zed 日志",
                                    label_en: "Zed Logs",
                                    category: AgentDataCategory::CacheAndLogs,
                                },
                                ChildRule {
                                    rel: "threads",
                                    label_zh: "Zed AI 对话线程库",
                                    label_en: "Zed Assistant Threads",
                                    category: AgentDataCategory::HistoryAndSessions,
                                },
                                ChildRule {
                                    rel: "extensions",
                                    label_zh: "Zed 已装扩展包",
                                    label_en: "Zed Installed Extensions",
                                    category: AgentDataCategory::RuntimePackages,
                                },
                            ],
                        );
                    }
                }
                HostOs::Linux => {
                    let share = xdg_data.join("zed");
                    if share.exists() {
                        roots.push(share.clone());
                        push_partitioned_root(
                            &mut entries,
                            &share,
                            "Zed 扩展与运行数据",
                            "Zed Extensions & Data",
                            &[
                                ChildRule {
                                    rel: "logs",
                                    label_zh: "Zed 日志",
                                    label_en: "Zed Logs",
                                    category: AgentDataCategory::CacheAndLogs,
                                },
                                ChildRule {
                                    rel: "threads",
                                    label_zh: "Zed AI 对话线程库",
                                    label_en: "Zed Assistant Threads",
                                    category: AgentDataCategory::HistoryAndSessions,
                                },
                                ChildRule {
                                    rel: "extensions",
                                    label_zh: "Zed 已装扩展包",
                                    label_en: "Zed Installed Extensions",
                                    category: AgentDataCategory::RuntimePackages,
                                },
                            ],
                        );
                    }
                    let cache_zed = xdg_cache.join("zed");
                    if cache_zed.exists() {
                        roots.push(cache_zed.clone());
                        push_standalone_entry(
                            &mut entries,
                            cache_zed,
                            "Zed 缓存目录",
                            "Zed Cache",
                            AgentDataCategory::CacheAndLogs,
                            true,
                            false,
                        );
                    }
                }
            }
        }
        ManagedAgentId::VsCode => {
            push_os_desktop_ide_dirs(
                paths,
                os,
                "Code",
                "vscode",
                "VS Code 用户配置目录",
                "VS Code User Data",
                true,
                &mut roots,
                &mut entries,
            );
            let copilot_skills = home.join(".copilot").join("skills");
            if copilot_skills.exists() {
                roots.push(copilot_skills.clone());
                push_standalone_entry(
                    &mut entries,
                    copilot_skills,
                    "Copilot Skills 目录 (~/.copilot/skills)",
                    "Copilot Skills (~/.copilot/skills)",
                    AgentDataCategory::ConfigAndAuth,
                    true,
                    false,
                );
            }
        }
    }

    (roots, entries)
}

fn os_desktop_config_dir_for_os(paths: &PreenPaths, os: HostOs, app_folder: &str) -> PathBuf {
    match os {
        HostOs::MacOs => paths
            .home_dir
            .join("Library/Application Support")
            .join(app_folder),
        HostOs::Windows => paths.home_dir.join("AppData/Roaming").join(app_folder),
        HostOs::Linux => paths.xdg_config_dir().join(app_folder),
    }
}

#[allow(clippy::too_many_arguments)]
fn push_os_desktop_ide_dirs(
    paths: &PreenPaths,
    os: HostOs,
    app_folder: &'static str,
    linux_cache_slug: &'static str,
    label_zh: &'static str,
    label_en: &'static str,
    always_show_primary: bool,
    roots: &mut Vec<PathBuf>,
    entries: &mut Vec<AgentDataPathInfo>,
) {
    let home = &paths.home_dir;
    let app_cfg = os_desktop_config_dir_for_os(paths, os, app_folder);
    if always_show_primary || app_cfg.exists() {
        roots.push(app_cfg.clone());
        push_ide_app_root(entries, &app_cfg, label_zh, label_en);
    }

    // Companion OS-specific cache & log locations outside the primary Roaming/Application Support dir
    let companion_caches: Vec<(PathBuf, String, String)> = match os {
        HostOs::MacOs => vec![
            (
                home.join("Library/Caches").join(app_folder),
                format!("{app_folder} macOS 系统缓存"),
                format!("{app_folder} macOS Cache"),
            ),
            (
                home.join("Library/Logs").join(app_folder),
                format!("{app_folder} macOS 运行日志"),
                format!("{app_folder} macOS Logs"),
            ),
        ],
        HostOs::Windows => vec![(
            home.join("AppData/Local").join(app_folder).join("Cache"),
            format!("{app_folder} 本地缓存 (%LOCALAPPDATA%)"),
            format!("{app_folder} LocalAppData Cache"),
        )],
        HostOs::Linux => vec![(
            home.join(".cache").join(linux_cache_slug),
            format!("{app_folder} XDG 缓存 (~/.cache/{linux_cache_slug})"),
            format!("{app_folder} XDG Cache"),
        )],
    };

    for (cpath, zh, en) in companion_caches {
        if cpath.exists() {
            roots.push(cpath.clone());
            let sz = path_size_bounded(&cpath);
            entries.push(AgentDataPathInfo {
                label_zh: zh,
                label_en: en,
                path: cpath,
                category: AgentDataCategory::CacheAndLogs,
                exists: true,
                is_file: false,
                size_bytes: sz,
                direct_cleanable: true,
            });
        }
    }
}

/// Inspects Kimi Code CLI 2.11.1 user data based on official `dist/main.mjs` paths:
/// - Default (`KIMI_CODE_HOME` unset or `~/.kimi-code`): partitions `~/.kimi-code` so `cache/`,
///   `logs/`, and `telemetry/` are slim-cleanable, `sessions/` and `user-history/` are optional,
///   while `bin/` (native `kimi` + `rg`) and `worktrees/` are protected on `FullReset`.
/// - Custom `KIMI_CODE_HOME`: NEVER adds the custom directory itself to `roots` (so even
///   `FullReset` cannot delete it wholesale or touch unrelated sibling files).
fn inspect_kimi_cli_data(
    home: &Path,
    custom_home: Option<&Path>,
    roots: &mut Vec<PathBuf>,
    entries: &mut Vec<AgentDataPathInfo>,
) {
    let default_root = home.join(".kimi-code");
    let Some(kimi_home) = custom_home else {
        if let Ok(meta) = fs::symlink_metadata(&default_root)
            && crate::platform::is_link_or_junction(&meta)
        {
            entries.push(AgentDataPathInfo {
                label_zh: "Kimi 配置目录 (~/.kimi-code 为软链，禁止穿透清理)".to_string(),
                label_en: "Kimi Config (~/.kimi-code is a symlink, traversal disabled)".to_string(),
                path: default_root,
                category: AgentDataCategory::ConfigAndAuth,
                exists: true,
                is_file: false,
                size_bytes: 0,
                direct_cleanable: false,
            });
            return;
        }
        roots.push(default_root.clone());
        push_partitioned_root(
            entries,
            &default_root,
            "Kimi 配置、凭证与 Skills (~/.kimi-code)",
            "Kimi Config, Credentials & Skills (~/.kimi-code)",
            &[
                ChildRule {
                    rel: "cache",
                    label_zh: "Kimi 缓存目录 (cache)",
                    label_en: "Kimi Cache (cache)",
                    category: AgentDataCategory::CacheAndLogs,
                },
                ChildRule {
                    rel: "logs",
                    label_zh: "Kimi 运行日志 (logs)",
                    label_en: "Kimi Runtime Logs (logs)",
                    category: AgentDataCategory::CacheAndLogs,
                },
                ChildRule {
                    rel: "telemetry",
                    label_zh: "Kimi 遥测缓存 (telemetry)",
                    label_en: "Kimi Telemetry Cache (telemetry)",
                    category: AgentDataCategory::CacheAndLogs,
                },
                ChildRule {
                    rel: "sessions",
                    label_zh: "Kimi 会话存档 (sessions)",
                    label_en: "Kimi Session Archives (sessions)",
                    category: AgentDataCategory::HistoryAndSessions,
                },
                ChildRule {
                    rel: "user-history",
                    label_zh: "命令与提示历史 (user-history)",
                    label_en: "Prompt History (user-history)",
                    category: AgentDataCategory::HistoryAndSessions,
                },
                ChildRule {
                    rel: "bin",
                    label_zh: "原生二进制与辅助工具 (bin，受保护)",
                    label_en: "Native Binary & Helpers (bin, Protected)",
                    category: AgentDataCategory::RuntimePackages,
                },
                ChildRule {
                    rel: "worktrees",
                    label_zh: "Git 工作树数据 (worktrees，受保护)",
                    label_en: "Git Worktrees (worktrees, Protected)",
                    category: AgentDataCategory::WorkspaceData,
                },
            ],
        );
        return;
    };

    // Guard against path traversal, home-root aliasing, and symlinked custom KIMI_CODE_HOME.
    let has_parent_dir = kimi_home
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir));
    let is_safe_custom_dir = !has_parent_dir
        && kimi_home != home
        && fs::symlink_metadata(kimi_home).is_ok_and(|meta| {
            !crate::platform::is_link_or_junction(&meta)
                && meta.is_dir()
                && fs::canonicalize(kimi_home).ok() != fs::canonicalize(home).ok()
        });
    let mut config_bytes = 0u64;
    let mut has_config = false;
    let mut sub_entries = Vec::new();

    if is_safe_custom_dir {
        const CONFIG_AND_AUTH: &[&str] = &[
            "config.toml",
            "tui.toml",
            "mcp.json",
            "credentials",
            "device_id",
            "business-ids.json",
            "region.json",
            "skills",
            "themes",
            "database",
            "store",
            "blobs",
            "locks",
            "server",
            "projects.json",
            "experimental-migrations.json",
        ];
        const CACHE_AND_LOGS: &[(&str, &str, &str)] = &[
            ("cache", "Kimi 缓存目录 (cache)", "Kimi Cache (cache)"),
            ("logs", "Kimi 运行日志 (logs)", "Kimi Runtime Logs (logs)"),
            (
                "telemetry",
                "Kimi 遥测缓存 (telemetry)",
                "Kimi Telemetry Cache (telemetry)",
            ),
        ];
        const SESSIONS: &[(&str, &str, &str)] = &[
            (
                "sessions",
                "Kimi 会话存档 (sessions)",
                "Kimi Session Archives (sessions)",
            ),
            (
                "user-history",
                "命令与提示历史 (user-history)",
                "Prompt History (user-history)",
            ),
        ];
        const PROTECTED: &[(&str, &str, &str, AgentDataCategory)] = &[
            (
                "bin",
                "原生二进制与辅助工具 (bin，受保护)",
                "Native Binary & Helpers (bin, Protected)",
                AgentDataCategory::RuntimePackages,
            ),
            (
                "worktrees",
                "Git 工作树数据 (worktrees，受保护)",
                "Git Worktrees (worktrees, Protected)",
                AgentDataCategory::WorkspaceData,
            ),
        ];

        for name in CONFIG_AND_AUTH {
            let child = kimi_home.join(name);
            if fs::symlink_metadata(&child).is_ok() {
                has_config = true;
                config_bytes = config_bytes.saturating_add(path_size_bounded(&child));
                // Track individual known config/auth entries only — never `kimi_home` itself!
                roots.push(child);
            }
        }
        for (name, zh, en) in CACHE_AND_LOGS {
            let child = kimi_home.join(name);
            if let Ok(meta) = fs::symlink_metadata(&child) {
                let sz = path_size_bounded(&child);
                roots.push(child.clone());
                sub_entries.push(AgentDataPathInfo {
                    label_zh: (*zh).to_string(),
                    label_en: (*en).to_string(),
                    path: child,
                    category: AgentDataCategory::CacheAndLogs,
                    exists: true,
                    is_file: meta.is_file(),
                    size_bytes: sz,
                    direct_cleanable: true,
                });
            }
        }
        for (name, zh, en) in SESSIONS {
            let child = kimi_home.join(name);
            if let Ok(meta) = fs::symlink_metadata(&child) {
                let sz = path_size_bounded(&child);
                roots.push(child.clone());
                sub_entries.push(AgentDataPathInfo {
                    label_zh: (*zh).to_string(),
                    label_en: (*en).to_string(),
                    path: child,
                    category: AgentDataCategory::HistoryAndSessions,
                    exists: true,
                    is_file: meta.is_file(),
                    size_bytes: sz,
                    direct_cleanable: true,
                });
            }
        }
        for (name, zh, en, cat) in PROTECTED {
            let child = kimi_home.join(name);
            if let Ok(meta) = fs::symlink_metadata(&child) {
                let sz = path_size_bounded(&child);
                roots.push(child.clone());
                sub_entries.push(AgentDataPathInfo {
                    label_zh: (*zh).to_string(),
                    label_en: (*en).to_string(),
                    path: child,
                    category: *cat,
                    exists: true,
                    is_file: meta.is_file(),
                    size_bytes: sz,
                    direct_cleanable: false,
                });
            }
        }
    }

    if has_config {
        entries.push(AgentDataPathInfo {
            label_zh: "Kimi 配置与凭证 (自定义 KIMI_CODE_HOME，禁止整目录删除)".to_string(),
            label_en: "Kimi Config & Auth (custom KIMI_CODE_HOME, wholesale delete disabled)"
                .to_string(),
            path: kimi_home.to_path_buf(),
            category: AgentDataCategory::ConfigAndAuth,
            exists: true,
            is_file: false,
            size_bytes: config_bytes,
            direct_cleanable: false,
        });
    } else if sub_entries.is_empty() {
        entries.push(AgentDataPathInfo {
            label_zh: "Kimi 配置与凭证 (自定义 KIMI_CODE_HOME)".to_string(),
            label_en: "Kimi Config & Auth (custom KIMI_CODE_HOME)".to_string(),
            path: kimi_home.join("config.toml"),
            category: AgentDataCategory::ConfigAndAuth,
            exists: false,
            is_file: true,
            size_bytes: 0,
            direct_cleanable: false,
        });
    }
    entries.extend(sub_entries);
}

/// Inspects `~/.gemini` strictly for Gemini CLI's own entries, completely ignoring Antigravity
/// sibling directories (`antigravity`, `antigravity-cli`, `config`) that share `~/.gemini/`.
fn inspect_gemini_cli_isolated(
    gemini_parent: &Path,
    roots: &mut Vec<PathBuf>,
    entries: &mut Vec<AgentDataPathInfo>,
) {
    const ANTIGRAVITY_RESERVED: &[&str] = &["antigravity", "antigravity-cli", "config"];

    let Ok(rd) = fs::read_dir(gemini_parent) else {
        entries.push(AgentDataPathInfo {
            label_zh: "Gemini CLI 配置文件 (~/.gemini/settings.json)".to_string(),
            label_en: "Gemini CLI Settings (~/.gemini/settings.json)".to_string(),
            path: gemini_parent.join("settings.json"),
            category: AgentDataCategory::ConfigAndAuth,
            exists: false,
            is_file: true,
            size_bytes: 0,
            direct_cleanable: true,
        });
        return;
    };

    let mut config_bytes = 0u64;
    let mut has_gemini_config = false;
    let mut sub_entries = Vec::new();

    let mut children: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    children.sort();

    for child in children {
        let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if ANTIGRAVITY_RESERVED.contains(&name) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&child) else {
            continue;
        };
        roots.push(child.clone());
        let sz = path_size_bounded(&child);
        let is_file = meta.is_file();

        match name {
            "tmp" => sub_entries.push(AgentDataPathInfo {
                label_zh: "Gemini 临时文件与缓存 (tmp)".to_string(),
                label_en: "Gemini Temp & Cache (tmp)".to_string(),
                path: child,
                category: AgentDataCategory::CacheAndLogs,
                exists: true,
                is_file,
                size_bytes: sz,
                direct_cleanable: true,
            }),
            "logs" => sub_entries.push(AgentDataPathInfo {
                label_zh: "Gemini 运行日志 (logs)".to_string(),
                label_en: "Gemini Runtime Logs".to_string(),
                path: child,
                category: AgentDataCategory::CacheAndLogs,
                exists: true,
                is_file,
                size_bytes: sz,
                direct_cleanable: true,
            }),
            "history" | "memories" => sub_entries.push(AgentDataPathInfo {
                label_zh: format!("Gemini 对话与检查点历史 ({name})"),
                label_en: format!("Gemini Conversation History ({name})"),
                path: child,
                category: AgentDataCategory::HistoryAndSessions,
                exists: true,
                is_file,
                size_bytes: sz,
                direct_cleanable: true,
            }),
            _ if is_file && (name.contains(".bak") || name.ends_with(".old")) => {
                sub_entries.push(AgentDataPathInfo {
                    label_zh: format!("历史配置备份 ({name})"),
                    label_en: format!("Config Backup ({name})"),
                    path: child,
                    category: AgentDataCategory::CacheAndLogs,
                    exists: true,
                    is_file: true,
                    size_bytes: sz,
                    direct_cleanable: true,
                });
            }
            _ => {
                has_gemini_config = true;
                config_bytes = config_bytes.saturating_add(sz);
            }
        }
    }

    if !has_gemini_config && sub_entries.is_empty() {
        entries.push(AgentDataPathInfo {
            label_zh: "Gemini CLI 配置文件 (~/.gemini/settings.json)".to_string(),
            label_en: "Gemini CLI Settings (~/.gemini/settings.json)".to_string(),
            path: gemini_parent.join("settings.json"),
            category: AgentDataCategory::ConfigAndAuth,
            exists: false,
            is_file: true,
            size_bytes: 0,
            direct_cleanable: true,
        });
        return;
    }

    if has_gemini_config {
        entries.push(AgentDataPathInfo {
            label_zh: "Gemini CLI 配置、OAuth 凭证与 Skills (~/.gemini)".to_string(),
            label_en: "Gemini CLI Config, OAuth & Skills (~/.gemini)".to_string(),
            path: gemini_parent.to_path_buf(),
            category: AgentDataCategory::ConfigAndAuth,
            exists: true,
            is_file: false,
            size_bytes: config_bytes,
            // Marked false so SafeSlim never deletes ~/.gemini wholesale; FullReset cleans via
            // `roots` which lists ONLY Gemini CLI's own children inside `~/.gemini`.
            direct_cleanable: false,
        });
    }
    entries.extend(sub_entries);
}

fn push_ide_app_root(
    out: &mut Vec<AgentDataPathInfo>,
    root: &Path,
    label_zh: &'static str,
    label_en: &'static str,
) {
    push_partitioned_root(
        out,
        root,
        label_zh,
        label_en,
        &[
            ChildRule {
                rel: "Cache",
                label_zh: "应用渲染缓存 (Cache)",
                label_en: "App Cache",
                category: AgentDataCategory::CacheAndLogs,
            },
            ChildRule {
                rel: "CachedData",
                label_zh: "V8 编译缓存 (CachedData)",
                label_en: "CachedData",
                category: AgentDataCategory::CacheAndLogs,
            },
            ChildRule {
                rel: "GPUCache",
                label_zh: "GPU 着色器缓存",
                label_en: "GPUCache",
                category: AgentDataCategory::CacheAndLogs,
            },
            ChildRule {
                rel: "logs",
                label_zh: "编辑器运行日志 (logs)",
                label_en: "Editor Logs",
                category: AgentDataCategory::CacheAndLogs,
            },
        ],
    );
}

fn push_standalone_entry(
    out: &mut Vec<AgentDataPathInfo>,
    path: PathBuf,
    label_zh: &'static str,
    label_en: &'static str,
    category: AgentDataCategory,
    direct_cleanable: bool,
    include_when_missing: bool,
) {
    let meta = fs::symlink_metadata(&path).ok();
    let exists = meta.is_some();
    if !exists && !include_when_missing {
        return;
    }
    let is_file = meta.as_ref().is_some_and(|m| m.is_file());
    let size_bytes = if exists { path_size_bounded(&path) } else { 0 };
    out.push(AgentDataPathInfo {
        label_zh: label_zh.to_string(),
        label_en: label_en.to_string(),
        path,
        category,
        exists,
        is_file,
        size_bytes,
        direct_cleanable,
    });
}

/// Inspects a root directory and carves out specific known child subdirectories/files so their
/// byte counts are never double-counted and `SafeSlim` can target only exact cache/session children.
fn push_partitioned_root(
    out: &mut Vec<AgentDataPathInfo>,
    root: &Path,
    root_label_zh: &'static str,
    root_label_en: &'static str,
    rules: &[ChildRule],
) {
    let root_exists = fs::symlink_metadata(root).is_ok();
    if !root_exists {
        out.push(AgentDataPathInfo {
            label_zh: root_label_zh.to_string(),
            label_en: root_label_en.to_string(),
            path: root.to_path_buf(),
            category: AgentDataCategory::ConfigAndAuth,
            exists: false,
            is_file: false,
            size_bytes: 0,
            direct_cleanable: true,
        });
        return;
    }

    let mut has_protected_children = false;
    let mut child_entries = Vec::new();
    let mut excluded_paths: Vec<PathBuf> = Vec::new();

    for rule in rules {
        let child_path = root.join(rule.rel);
        let Ok(meta) = fs::symlink_metadata(&child_path) else {
            continue;
        };
        let sz = path_size_bounded(&child_path);
        excluded_paths.push(child_path.clone());
        if matches!(
            rule.category,
            AgentDataCategory::RuntimePackages | AgentDataCategory::WorkspaceData
        ) {
            has_protected_children = true;
        }
        let direct_cleanable = !matches!(
            rule.category,
            AgentDataCategory::RuntimePackages | AgentDataCategory::WorkspaceData
        );
        child_entries.push(AgentDataPathInfo {
            label_zh: rule.label_zh.to_string(),
            label_en: rule.label_en.to_string(),
            path: child_path,
            category: rule.category,
            exists: true,
            is_file: meta.is_file(),
            size_bytes: sz,
            direct_cleanable,
        });
    }

    // Auto-detect `*.bak.*` backup clutter directly inside root (e.g. `openclaw.json.bak.1`).
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.flatten() {
            let p = entry.path();
            if child_entries.iter().any(|c| c.path == p) {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if (name.contains(".bak") || name.ends_with(".old"))
                && let Ok(meta) = fs::symlink_metadata(&p)
                && meta.is_file()
            {
                let sz = meta.len();
                excluded_paths.push(p.clone());
                child_entries.push(AgentDataPathInfo {
                    label_zh: format!("历史配置备份 ({name})"),
                    label_en: format!("Config Backup ({name})"),
                    path: p,
                    category: AgentDataCategory::CacheAndLogs,
                    exists: true,
                    is_file: true,
                    size_bytes: sz,
                    direct_cleanable: true,
                });
            }
        }
    }

    // Single-pass scan of `root` skipping already-measured `excluded_paths` subtrees: avoids double
    // directory recursion and prevents `saturating_sub` underflow to `0 B` on >100k-file IDE caches!
    let remaining_config_bytes = path_size_bounded_excluding(root, &excluded_paths);
    out.push(AgentDataPathInfo {
        label_zh: root_label_zh.to_string(),
        label_en: root_label_en.to_string(),
        path: root.to_path_buf(),
        category: AgentDataCategory::ConfigAndAuth,
        exists: true,
        is_file: false,
        size_bytes: remaining_config_bytes,
        direct_cleanable: !has_protected_children,
    });
    out.extend(child_entries);
}

/// Symlink-safe bounded filesystem byte size calculator (never follows symlinks).
pub fn path_size_bounded(root: &Path) -> u64 {
    path_size_bounded_excluding(root, &[])
}

fn path_size_bounded_excluding(root: &Path, excluded: &[PathBuf]) -> u64 {
    let mut total = 0u64;
    let mut visited = 0usize;
    accumulate_size(root, excluded, 0, &mut visited, &mut total);
    total
}

fn accumulate_size(
    path: &Path,
    excluded: &[PathBuf],
    depth: usize,
    visited: &mut usize,
    total: &mut u64,
) {
    if *visited >= SIZE_SCAN_MAX_ENTRIES || depth > SIZE_SCAN_MAX_DEPTH {
        return;
    }
    if depth > 0 && excluded.iter().any(|ex| ex == path) {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    *visited += 1;
    if crate::platform::is_link_or_junction(&meta) {
        return;
    }
    let ft = meta.file_type();
    if ft.is_file() {
        *total = total.saturating_add(meta.len());
        return;
    }
    if ft.is_dir()
        && let Ok(rd) = fs::read_dir(path)
    {
        for entry in rd.flatten() {
            if *visited >= SIZE_SCAN_MAX_ENTRIES {
                break;
            }
            accumulate_size(&entry.path(), excluded, depth + 1, visited, total);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[cfg(unix)]
    fn write_mock_executable(path: &Path, content: &str) {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }

    #[cfg(not(unix))]
    fn write_mock_executable(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn cli_aliases_and_bilingual_labels_have_zero_cjk_leaks_in_en() {
        assert_eq!(
            ManagedAgentId::from_cli_name("claude"),
            Some(ManagedAgentId::ClaudeCode)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("omp"),
            Some(ManagedAgentId::Omp)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("oh-my-pi"),
            Some(ManagedAgentId::Omp)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("pi"),
            Some(ManagedAgentId::Pi)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("openclaw"),
            Some(ManagedAgentId::OpenClaw)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("agy"),
            Some(ManagedAgentId::Antigravity)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("kimi"),
            Some(ManagedAgentId::KimiCli)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("kimi-cli"),
            Some(ManagedAgentId::KimiCli)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("kimi-code"),
            Some(ManagedAgentId::KimiCli)
        );
        assert_eq!(
            ManagedAgentId::from_cli_name("kimi-code-cli"),
            Some(ManagedAgentId::KimiCli)
        );
        assert_eq!(ManagedAgentId::ALL.len(), 22);
        assert_eq!(
            ManagedAgentId::KimiCli.npm_package(),
            Some("@moonshot-ai/kimi-code")
        );
        assert_eq!(ManagedAgentId::KimiCli.pypi_package(), None);
        assert_eq!(ManagedAgentId::KimiCli.cli_binary_names(), &["kimi"]);
        assert_eq!(
            ManagedAgentId::KimiCli.linked_adapter(),
            Some(AgentId::KimiCli)
        );

        for &agent in ManagedAgentId::ALL {
            let en = agent.summary_localized(Language::EnUs);
            assert!(!en.is_empty());
            assert!(
                !en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "CJK leak in {agent:?}: {en}"
            );
        }
    }

    #[test]
    fn sandbox_inventory_detects_binaries_channels_residual_data_and_non_overlapping_sizes() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();

        // 1. Standalone OMP binary + `~/.omp` with config, cache, and history
        let omp_bin = paths.home_dir.join(".local/bin/omp");
        write_mock_executable(&omp_bin, "#!/bin/sh\necho 'omp 0.8.4'\n");
        fs::create_dir_all(paths.home_dir.join(".omp/agent")).unwrap();
        fs::create_dir_all(paths.home_dir.join(".omp/cache")).unwrap();
        fs::write(
            paths.home_dir.join(".omp/agent/config.yml"),
            vec![b'a'; 200],
        )
        .unwrap();
        fs::write(paths.home_dir.join(".omp/cache/blob.bin"), vec![b'c'; 1000]).unwrap();
        fs::write(paths.home_dir.join(".omp/history.db"), vec![b'h'; 500]).unwrap();

        // 2. Bun-installed Pi binary
        let pi_bin = paths.home_dir.join(".bun/bin/pi");
        write_mock_executable(&pi_bin, "#!/bin/sh\necho '0.14.2'\n");

        // 3. Residual OpenClaw directory (no binary installed) + `.openclaw.update-captures`
        fs::create_dir_all(paths.home_dir.join(".openclaw/logs")).unwrap();
        fs::create_dir_all(paths.home_dir.join(".openclaw/workspace")).unwrap();
        fs::create_dir_all(paths.home_dir.join(".openclaw.update-captures")).unwrap();
        fs::write(
            paths.home_dir.join(".openclaw/openclaw.json"),
            vec![b'{'; 120],
        )
        .unwrap();
        fs::write(
            paths.home_dir.join(".openclaw/logs/gateway.log"),
            vec![b'l'; 800],
        )
        .unwrap();
        fs::write(
            paths.home_dir.join(".openclaw/workspace/notes.md"),
            vec![b'w'; 400],
        )
        .unwrap();
        fs::write(
            paths.home_dir.join(".openclaw.update-captures/cap.tar"),
            vec![b'u'; 600],
        )
        .unwrap();

        let snap = scan_agent_inventory(&paths, false);
        assert_eq!(snap.installed_count, 2);
        assert_eq!(snap.residual_count, 1);

        let omp = snap.get(ManagedAgentId::Omp).unwrap();
        assert_eq!(omp.presence, AgentPresence::Installed);
        assert_eq!(
            omp.primary_channel(),
            Some(AgentInstallChannel::NativeStandalone)
        );
        // 200 + 1000 + 500 = 1700 exact (no double counting!)
        assert_eq!(omp.total_data_bytes, 1700);
        assert_eq!(omp.reclaimable_slim_bytes, 1000);
        assert_eq!(omp.reclaimable_with_sessions_bytes, 1500);

        let pi = snap.get(ManagedAgentId::Pi).unwrap();
        assert_eq!(pi.presence, AgentPresence::Installed);
        assert_eq!(pi.primary_channel(), Some(AgentInstallChannel::Bun));

        let claw = snap.get(ManagedAgentId::OpenClaw).unwrap();
        assert_eq!(claw.presence, AgentPresence::ResidualDataOnly);
        assert_eq!(claw.total_data_bytes, 120 + 800 + 400 + 600);
        assert_eq!(claw.reclaimable_slim_bytes, 800 + 600);
    }

    #[test]
    fn extract_version_token_parses_real_world_cli_outputs() {
        assert_eq!(
            extract_version_token("2.0.76 (Claude Code)"),
            Some("2.0.76".to_string())
        );
        assert_eq!(
            extract_version_token("codex-cli v0.42.0-beta.1\n"),
            Some("0.42.0-beta.1".to_string())
        );
        assert_eq!(
            extract_version_token("omp version 1.3.9 (linux-x64)"),
            Some("1.3.9".to_string())
        );
        assert_eq!(
            extract_version_token("omp/19.7.1\n"),
            Some("19.7.1".to_string())
        );
    }

    #[test]
    fn windows_os_layout_discovers_fnm_scoop_winget_codex_and_goose_appdata() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let home = &paths.home_dir;

        // 1. Windows fnm stores `.cmd` shims directly in `installation/` (no `bin/` subdir)
        write_mock_executable(
            &home.join("AppData/Roaming/fnm/node-versions/v22.14.0/installation/pi.cmd"),
            "@echo off\r\n",
        );
        // 2. Scoop shim for Crush
        write_mock_executable(&home.join("scoop/shims/crush.exe"), "MZ");
        // 3. WinGet link for Claude Code
        write_mock_executable(
            &home.join("AppData/Local/Microsoft/WinGet/Links/claude.exe"),
            "MZ",
        );
        // 4. Codex Windows PowerShell standalone binary
        write_mock_executable(
            &home.join("AppData/Local/Programs/OpenAI/Codex/bin/codex.exe"),
            "MZ",
        );
        // 5. Goose Windows `%APPDATA%\Block\goose` config + logs
        fs::create_dir_all(home.join("AppData/Roaming/Block/goose/config")).unwrap();
        fs::create_dir_all(home.join("AppData/Roaming/Block/goose/logs")).unwrap();
        fs::write(
            home.join("AppData/Roaming/Block/goose/config/config.yaml"),
            vec![b'y'; 128],
        )
        .unwrap();
        fs::write(
            home.join("AppData/Roaming/Block/goose/logs/goose.log"),
            vec![b'l'; 512],
        )
        .unwrap();

        let snap = scan_agent_inventory_for_os(&paths, HostOs::Windows, false);

        let pi = snap.get(ManagedAgentId::Pi).unwrap();
        assert_eq!(pi.presence, AgentPresence::Installed);
        assert_eq!(pi.primary_channel(), Some(AgentInstallChannel::Npm));

        let crush = snap.get(ManagedAgentId::Crush).unwrap();
        assert_eq!(crush.presence, AgentPresence::Installed);
        assert_eq!(crush.primary_channel(), Some(AgentInstallChannel::Scoop));
        assert!(crush.can_uninstall_binary);

        let claude = snap.get(ManagedAgentId::ClaudeCode).unwrap();
        assert_eq!(claude.presence, AgentPresence::Installed);
        assert_eq!(claude.primary_channel(), Some(AgentInstallChannel::Winget));
        assert!(claude.can_uninstall_binary);

        let codex = snap.get(ManagedAgentId::Codex).unwrap();
        assert_eq!(codex.presence, AgentPresence::Installed);
        assert_eq!(
            codex.primary_channel(),
            Some(AgentInstallChannel::NativeStandalone)
        );

        let goose = snap.get(ManagedAgentId::Goose).unwrap();
        assert_eq!(goose.presence, AgentPresence::ResidualDataOnly);
        assert_eq!(goose.total_data_bytes, 128 + 512);
        assert_eq!(goose.reclaimable_slim_bytes, 512);
    }

    #[test]
    fn macos_os_layout_discovers_zed_library_caches_and_openclaw_launchagent() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let home = &paths.home_dir;

        fs::create_dir_all(home.join("Library/Application Support/Zed/threads")).unwrap();
        fs::create_dir_all(home.join("Library/Application Support/Zed/extensions")).unwrap();
        fs::create_dir_all(home.join("Library/Caches/Zed")).unwrap();
        fs::create_dir_all(home.join("Library/Logs/Zed")).unwrap();
        fs::write(
            home.join("Library/Application Support/Zed/threads/t.db"),
            vec![b't'; 300],
        )
        .unwrap();
        fs::write(
            home.join("Library/Application Support/Zed/extensions/ext.wasm"),
            vec![b'e'; 700],
        )
        .unwrap();
        fs::write(home.join("Library/Caches/Zed/cache.bin"), vec![b'c'; 400]).unwrap();
        fs::write(home.join("Library/Logs/Zed/Zed.log"), vec![b'l'; 200]).unwrap();

        // Orphaned macOS OpenClaw LaunchAgent plist
        fs::create_dir_all(home.join("Library/LaunchAgents")).unwrap();
        fs::write(
            home.join("Library/LaunchAgents/ai.openclaw.gateway.plist"),
            vec![b'p'; 150],
        )
        .unwrap();

        let snap = scan_agent_inventory_for_os(&paths, HostOs::MacOs, false);

        let zed = snap.get(ManagedAgentId::Zed).unwrap();
        assert_eq!(zed.presence, AgentPresence::ResidualDataOnly);
        assert_eq!(zed.total_data_bytes, 300 + 700 + 400 + 200);
        assert_eq!(zed.reclaimable_slim_bytes, 400 + 200);
        assert_eq!(zed.reclaimable_with_sessions_bytes, 400 + 200 + 300);

        let claw = snap.get(ManagedAgentId::OpenClaw).unwrap();
        assert_eq!(claw.presence, AgentPresence::ResidualDataOnly);
        assert_eq!(claw.total_data_bytes, 150);
    }

    #[test]
    fn gemini_cli_and_antigravity_share_dot_gemini_without_cross_contamination() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let home = &paths.home_dir;

        // `agy` is installed and has `~/.gemini/antigravity-cli` + `~/.gemini/config`
        write_mock_executable(&home.join(".local/bin/agy"), "#!/bin/sh\necho '1.5.32'\n");
        fs::create_dir_all(home.join(".gemini/antigravity-cli/brain")).unwrap();
        fs::create_dir_all(home.join(".gemini/antigravity-cli/cache")).unwrap();
        fs::create_dir_all(home.join(".gemini/config")).unwrap();
        fs::write(
            home.join(".gemini/antigravity-cli/brain/note.md"),
            vec![b'b'; 2000],
        )
        .unwrap();
        fs::write(
            home.join(".gemini/antigravity-cli/cache/tmp.bin"),
            vec![b'c'; 500],
        )
        .unwrap();
        fs::write(home.join(".gemini/config/mcp_config.json"), vec![b'{'; 80]).unwrap();

        // 1. With NO Gemini CLI files present, Gemini CLI MUST be NotInstalled (0 B), NOT Residual!
        let snap1 = scan_agent_inventory(&paths, false);
        let gemini1 = snap1.get(ManagedAgentId::GeminiCli).unwrap();
        assert_eq!(gemini1.presence, AgentPresence::NotInstalled);
        assert_eq!(gemini1.total_data_bytes, 0);

        let agy1 = snap1.get(ManagedAgentId::Antigravity).unwrap();
        assert_eq!(agy1.presence, AgentPresence::Installed);
        assert_eq!(agy1.total_data_bytes, 2000 + 500 + 80);
        assert_eq!(agy1.reclaimable_slim_bytes, 500);

        // 2. Add Gemini CLI residual files (`settings.json` + `history/`), verify clean isolation
        fs::create_dir_all(home.join(".gemini/history")).unwrap();
        fs::write(home.join(".gemini/settings.json"), vec![b's'; 120]).unwrap();
        fs::write(home.join(".gemini/history/chat.json"), vec![b'h'; 300]).unwrap();

        let snap2 = scan_agent_inventory(&paths, false);
        let gemini2 = snap2.get(ManagedAgentId::GeminiCli).unwrap();
        assert_eq!(gemini2.presence, AgentPresence::ResidualDataOnly);
        assert_eq!(gemini2.total_data_bytes, 120 + 300);
    }

    #[test]
    fn kimi_cli_v2_detects_native_and_npm_channels_partitions_home_and_ignores_legacy_dot_kimi() {
        let tmp = TempDir::new().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        paths.ensure_base_dirs().unwrap();
        let home = &paths.home_dir;

        // 1. Native standalone binary at `~/.kimi-code/bin/kimi`
        let native_bin = home.join(".kimi-code/bin/kimi");
        write_mock_executable(&native_bin, "#!/bin/sh\necho '2.11.1'\n");
        // 2. npm global install shadow binary
        let npm_bin = home.join(".npm-global/bin/kimi");
        write_mock_executable(&npm_bin, "#!/bin/sh\necho '2.11.1'\n");

        // Populate default `~/.kimi-code` paths matching official Kimi Code CLI 2.11.1
        for rel in [
            ".kimi-code/credentials",
            ".kimi-code/skills/demo",
            ".kimi-code/cache/client-configs",
            ".kimi-code/logs",
            ".kimi-code/telemetry",
            ".kimi-code/sessions/s1",
            ".kimi-code/user-history",
            ".kimi-code/worktrees/wt1",
            // Legacy 1.x `~/.kimi` must NOT be attributed to Kimi Code CLI 2.11.1
            ".kimi",
        ] {
            fs::create_dir_all(home.join(rel)).unwrap();
        }
        fs::write(home.join(".kimi-code/config.toml"), vec![b'c'; 100]).unwrap();
        fs::write(home.join(".kimi-code/tui.toml"), vec![b'v'; 40]).unwrap();
        fs::write(home.join(".kimi-code/mcp.json"), vec![b'm'; 50]).unwrap();
        fs::write(home.join(".kimi-code/device_id"), vec![b'd'; 32]).unwrap();
        fs::write(home.join(".kimi-code/business-ids.json"), vec![b'b'; 24]).unwrap();
        fs::write(home.join(".kimi-code/region.json"), vec![b'g'; 16]).unwrap();
        fs::write(home.join(".kimi-code/projects.json"), vec![b'j'; 20]).unwrap();
        fs::write(
            home.join(".kimi-code/credentials/kimi-code.json"),
            vec![b't'; 80],
        )
        .unwrap();
        fs::write(home.join(".kimi-code/skills/demo/SKILL.md"), vec![b's'; 60]).unwrap();
        fs::write(
            home.join(".kimi-code/cache/client-configs/c.json"),
            vec![b'p'; 200],
        )
        .unwrap();
        fs::write(home.join(".kimi-code/logs/kimi-code.log"), vec![b'l'; 300]).unwrap();
        fs::write(home.join(".kimi-code/telemetry/q.jsonl"), vec![b'e'; 100]).unwrap();
        fs::write(
            home.join(".kimi-code/sessions/s1/events.jsonl"),
            vec![b'w'; 400],
        )
        .unwrap();
        fs::write(home.join(".kimi-code/user-history/h.txt"), vec![b'u'; 70]).unwrap();
        fs::write(home.join(".kimi-code/bin/rg"), vec![b'r'; 500]).unwrap();
        fs::write(
            home.join(".kimi-code/worktrees/wt1/file.rs"),
            vec![b'n'; 110],
        )
        .unwrap();
        fs::write(home.join(".kimi/legacy.toml"), vec![b'x'; 999]).unwrap();

        let snap = scan_agent_inventory(&paths, false);
        let kimi = snap.get(ManagedAgentId::KimiCli).unwrap();
        assert_eq!(kimi.presence, AgentPresence::Installed);
        assert!(kimi.can_uninstall_binary);
        assert!(
            kimi.binaries
                .iter()
                .any(|b| b.path == native_bin && b.channel == AgentInstallChannel::NativeStandalone)
        );
        assert!(
            kimi.binaries
                .iter()
                .any(|b| b.path == npm_bin && b.channel == AgentInstallChannel::Npm)
        );

        let native_bin_len = fs::metadata(&native_bin).unwrap().len();
        let config_bytes = 100 + 40 + 50 + 32 + 24 + 16 + 20 + 80 + 60;
        let cache_bytes = 200 + 300 + 100;
        let session_bytes = 400 + 70;
        let runtime_bytes = 500 + native_bin_len;
        let worktree_bytes = 110;
        assert_eq!(
            kimi.total_data_bytes,
            config_bytes + cache_bytes + session_bytes + runtime_bytes + worktree_bytes
        );
        assert_eq!(kimi.reclaimable_slim_bytes, cache_bytes);
        assert_eq!(
            kimi.reclaimable_with_sessions_bytes,
            cache_bytes + session_bytes
        );
    }

    #[test]
    fn kimi_cli_custom_home_excludes_root_protects_bin_and_preserves_siblings() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let custom_home = home.join("custom-kimi-code-home");
        fs::create_dir_all(custom_home.join("logs")).unwrap();
        fs::create_dir_all(custom_home.join("credentials")).unwrap();
        fs::create_dir_all(custom_home.join("bin")).unwrap();
        fs::create_dir_all(custom_home.join("worktrees")).unwrap();
        fs::write(custom_home.join("config.toml"), vec![b'c'; 40]).unwrap();
        fs::write(custom_home.join("credentials/tok.json"), vec![b't'; 30]).unwrap();
        fs::write(custom_home.join("logs/kimi-code.log"), vec![b'l'; 120]).unwrap();
        fs::write(custom_home.join("bin/kimi"), vec![b'b'; 50]).unwrap();
        fs::write(custom_home.join("worktrees/wt.txt"), vec![b'w'; 25]).unwrap();
        fs::write(custom_home.join("unrelated-user-file.txt"), vec![b'u'; 777]).unwrap();

        let mut roots = Vec::new();
        let mut entries = Vec::new();
        inspect_kimi_cli_data(&home, Some(&custom_home), &mut roots, &mut entries);

        // `custom_home` itself and `~/.kimi-code` itself MUST NEVER be in `roots`!
        assert!(!roots.contains(&custom_home));
        assert!(!roots.contains(&home.join(".kimi-code")));
        assert!(!roots.contains(&custom_home.join("unrelated-user-file.txt")));

        let total: u64 = entries
            .iter()
            .filter(|e| e.exists)
            .map(|e| e.size_bytes)
            .sum();
        assert_eq!(total, 40 + 30 + 120 + 50 + 25);
        assert!(
            entries
                .iter()
                .any(|e| e.path == custom_home.join("bin") && !e.direct_cleanable)
        );
        assert!(
            entries
                .iter()
                .any(|e| e.path == custom_home.join("worktrees") && !e.direct_cleanable)
        );
        assert!(
            entries
                .iter()
                .any(|e| e.path == custom_home && !e.direct_cleanable)
        );

        // When custom KIMI_CODE_HOME is `home` itself, refuse to enumerate/clean `home/logs` etc.
        fs::create_dir_all(home.join("logs")).unwrap();
        let mut home_roots = Vec::new();
        let mut home_entries = Vec::new();
        inspect_kimi_cli_data(&home, Some(&home), &mut home_roots, &mut home_entries);
        assert!(home_roots.is_empty());

        // When custom KIMI_CODE_HOME is a symlink, refuse to traverse into its target.
        #[cfg(unix)]
        {
            let link_home = home.join("kimi-symlink");
            std::os::unix::fs::symlink(&custom_home, &link_home).unwrap();
            let mut link_roots = Vec::new();
            let mut link_entries = Vec::new();
            inspect_kimi_cli_data(&home, Some(&link_home), &mut link_roots, &mut link_entries);
            assert!(link_roots.is_empty());
        }
    }
}
