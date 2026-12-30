//! Domain models for Preen: supported AI coding Agents, capabilities, Skill & Mount catalog
//! metadata, MCP server definitions, drift & auto-configuration plans, and MCP probe reports.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::PathBuf,
    str::FromStr,
};

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{platform::AppliedMountKind, secret::normalize_env_placeholders};

fn default_true() -> bool {
    true
}

fn default_max_depth() -> u8 {
    3
}

/// Capability matrix describing what each host AI Agent natively supports.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    pub supports_mcp: bool,
    pub supports_skills: bool,
    pub supports_http: bool,
    pub supports_sse: bool,
    pub supports_universal_skills: bool,
}

/// Supported local AI coding Agents managed by Preen (17 mainstream clients).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub enum AgentId {
    #[serde(rename = "claude-code")]
    ClaudeCode,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "gemini-cli")]
    GeminiCli,
    #[serde(rename = "cursor")]
    Cursor,
    #[serde(rename = "windsurf")]
    Windsurf,
    #[serde(rename = "opencode")]
    OpenCode,
    #[serde(rename = "omp")]
    Omp,
    #[serde(rename = "pi")]
    Pi,
    #[serde(rename = "cline")]
    Cline,
    #[serde(rename = "antigravity")]
    Antigravity,
    #[serde(rename = "kimi-cli")]
    KimiCli,
    #[serde(rename = "claude-desktop")]
    ClaudeDesktop,
    #[serde(rename = "vscode-copilot")]
    VsCodeCopilot,
    #[serde(rename = "roo-code")]
    RooCode,
    #[serde(rename = "zed")]
    Zed,
    #[serde(rename = "trae")]
    Trae,
    #[serde(rename = "kiro")]
    Kiro,
}

impl AgentId {
    pub const ALL: [Self; 17] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::GeminiCli,
        Self::Cursor,
        Self::Windsurf,
        Self::OpenCode,
        Self::Omp,
        Self::Pi,
        Self::Cline,
        Self::Antigravity,
        Self::KimiCli,
        Self::ClaudeDesktop,
        Self::VsCodeCopilot,
        Self::RooCode,
        Self::Zed,
        Self::Trae,
        Self::Kiro,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::OpenCode => "opencode",
            Self::Omp => "omp",
            Self::Pi => "pi",
            Self::Cline => "cline",
            Self::Antigravity => "antigravity",
            Self::KimiCli => "kimi-cli",
            Self::ClaudeDesktop => "claude-desktop",
            Self::VsCodeCopilot => "vscode-copilot",
            Self::RooCode => "roo-code",
            Self::Zed => "zed",
            Self::Trae => "trae",
            Self::Kiro => "kiro",
        }
    }

    pub const fn short_alias(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::OpenCode => "opencode",
            Self::Omp => "omp",
            Self::Pi => "pi",
            Self::Cline => "cline",
            Self::Antigravity => "antigravity",
            Self::KimiCli => "kimi",
            Self::ClaudeDesktop => "claude-desktop",
            Self::VsCodeCopilot => "vscode",
            Self::RooCode => "roo",
            Self::Zed => "zed",
            Self::Trae => "trae",
            Self::Kiro => "kiro",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::GeminiCli => "Gemini CLI",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::OpenCode => "OpenCode",
            Self::Omp => "Oh My Pi (OMP)",
            Self::Pi => "Pi Coding Agent",
            Self::Cline => "Cline",
            Self::Antigravity => "Antigravity",
            Self::KimiCli => "Kimi Code CLI",
            Self::ClaudeDesktop => "Claude Desktop",
            Self::VsCodeCopilot => "VS Code / Copilot",
            Self::RooCode => "Roo Code",
            Self::Zed => "Zed",
            Self::Trae => "Trae",
            Self::Kiro => "Kiro",
        }
    }

    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::ClaudeCode => "~/.claude.json · ~/.claude/skills/",
            Self::Codex => "~/.codex/config.toml · ~/.codex/skills/",
            Self::GeminiCli => "~/.gemini/settings.json · ~/.gemini/skills/",
            Self::Cursor => "~/.cursor/mcp.json · ~/.cursor/skills/",
            Self::Windsurf => "~/.codeium/windsurf/mcp_config.json · ~/.codeium/windsurf/skills/",
            Self::OpenCode => "~/.config/opencode/opencode.json · ~/.config/opencode/skills/",
            Self::Omp => "~/.omp/agent/mcp.json · ~/.omp/agent/skills/",
            Self::Pi => "~/.pi/agent/mcp.json · ~/.pi/agent/skills/",
            Self::Cline => "IDE cline_mcp_settings.json · ~/.cline/skills/",
            Self::Antigravity => "~/.gemini/antigravity/mcp_config.json · skills/",
            Self::KimiCli => "~/.kimi-code/mcp.json · ~/.kimi-code/skills/",
            Self::ClaudeDesktop => "Claude/claude_desktop_config.json (MCP only)",
            Self::VsCodeCopilot => "Code/User/mcp.json · ~/.copilot/skills/",
            Self::RooCode => "IDE roo-cline mcp_settings.json · ~/.roo/skills/",
            Self::Zed => "~/.config/zed/settings.json (MCP only)",
            Self::Trae => "Trae/User/mcp.json · ~/.trae/skills/",
            Self::Kiro => "~/.kiro/settings/mcp.json · ~/.kiro/skills/",
        }
    }

    pub const fn capabilities(&self) -> AgentCapabilities {
        match self {
            Self::ClaudeCode => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: false,
            },
            Self::Codex => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: false,
                supports_universal_skills: true,
            },
            Self::GeminiCli => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::Cursor => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::Windsurf => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::OpenCode => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::Omp => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::Pi => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: false,
                supports_universal_skills: true,
            },
            Self::Cline => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::Antigravity => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: false,
                supports_universal_skills: true,
            },
            Self::KimiCli => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::ClaudeDesktop => AgentCapabilities {
                supports_mcp: true,
                supports_skills: false,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: false,
            },
            Self::VsCodeCopilot => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::RooCode => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::Zed => AgentCapabilities {
                supports_mcp: true,
                supports_skills: false,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: false,
            },
            Self::Trae => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
            Self::Kiro => AgentCapabilities {
                supports_mcp: true,
                supports_skills: true,
                supports_http: true,
                supports_sse: true,
                supports_universal_skills: true,
            },
        }
    }

    pub const fn supports_mcp(&self) -> bool {
        self.capabilities().supports_mcp
    }

    pub const fn supports_skills(&self) -> bool {
        self.capabilities().supports_skills
    }

    pub const fn supports_http(&self) -> bool {
        self.capabilities().supports_http
    }

    pub const fn supports_sse(&self) -> bool {
        self.capabilities().supports_sse
    }

    pub const fn supports_universal_skills(&self) -> bool {
        self.capabilities().supports_universal_skills
    }

    pub fn parse_list(csv: &str) -> Result<BTreeSet<Self>> {
        let mut set = BTreeSet::new();
        for token in csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if token.eq_ignore_ascii_case("all") {
                set.extend(Self::ALL);
            } else {
                set.insert(token.parse::<Self>()?);
            }
        }
        if set.is_empty() {
            bail!(
                "请至少指定一个目标 Agent（claude, codex, gemini, cursor, windsurf, opencode, omp, pi, cline, antigravity, kimi, claude-desktop, vscode, roo, zed, trae, kiro 或 all）"
            );
        }
        Ok(set)
    }

    /// Parses a comma-separated Agent list supporting `detected`, `all`, and individual aliases.
    /// Returns a deduplicated list preserving token order.
    pub fn parse_list_with_detected(csv: &str, detected: &BTreeSet<Self>) -> Result<Vec<Self>> {
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        let mut saw_detected = false;

        for token in csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if token.eq_ignore_ascii_case("all") {
                for a in Self::ALL {
                    if seen.insert(a) {
                        out.push(a);
                    }
                }
            } else if token.eq_ignore_ascii_case("detected") {
                saw_detected = true;
                for &a in detected {
                    if seen.insert(a) {
                        out.push(a);
                    }
                }
            } else {
                let agent = token.parse::<Self>()?;
                if seen.insert(agent) {
                    out.push(agent);
                }
            }
        }

        if out.is_empty() {
            if saw_detected {
                bail!("当前本机未检出任何已安装的 AI Agent 客户端");
            }
            bail!(
                "请至少指定一个目标 Agent（detected, all 或具体客户端名，如 claude, codex, cursor, antigravity, vscode）"
            );
        }
        Ok(out)
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claudecode" => Ok(Self::ClaudeCode),
            "codex" | "codex-cli" => Ok(Self::Codex),
            "gemini" | "gemini-cli" | "geminicli" => Ok(Self::GeminiCli),
            "cursor" => Ok(Self::Cursor),
            "windsurf" | "codeium" => Ok(Self::Windsurf),
            "opencode" | "open-code" => Ok(Self::OpenCode),
            "omp" | "oh-my-pi" | "ohmypi" => Ok(Self::Omp),
            "pi" | "pi-coding-agent" | "pi-agent" => Ok(Self::Pi),
            "cline" | "claude-dev" => Ok(Self::Cline),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "kimi" | "kimi-cli" | "kimi-code" | "kimi-code-cli" => Ok(Self::KimiCli),
            "claude-desktop" | "claudedesktop" | "claude_desktop" => Ok(Self::ClaudeDesktop),
            "vscode" | "vscode-copilot" | "copilot" | "github-copilot" | "vs-code" => {
                Ok(Self::VsCodeCopilot)
            }
            "roo" | "roo-code" | "roocode" | "roo-cline" => Ok(Self::RooCode),
            "zed" => Ok(Self::Zed),
            "trae" => Ok(Self::Trae),
            "kiro" => Ok(Self::Kiro),
            other => bail!(
                "不支持的 Agent 标识 `{other}`（可选：claude-code, codex, gemini-cli, cursor, windsurf, opencode, omp, pi, cline, antigravity, kimi-cli, claude-desktop, vscode-copilot, roo-code, zed, trae, kiro）"
            ),
        }
    }
}

/// Host installation/configuration detection fidelity for an Agent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionStatus {
    /// Agent config file or skills directory already exists on disk.
    Configured,
    /// Agent binary on `PATH` or host application/extension directory exists, ready for config.
    Installed,
    /// No local traces found on this machine.
    #[default]
    NotFound,
}

impl DetectionStatus {
    pub const fn is_detected(self) -> bool {
        !matches!(self, Self::NotFound)
    }
}

/// Skill directory mounting strategy across host Agent `skills/` directories.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MountPolicy {
    #[default]
    #[serde(alias = "auto", alias = "symlink-preferred")]
    SymlinkPreferred,
    #[serde(alias = "copy-only")]
    CopyOnly,
}

impl MountPolicy {
    pub const fn label_localized(self, lang: crate::i18n::Language) -> &'static str {
        lang.mount_policy_label(self)
    }

    pub fn label(self) -> &'static str {
        self.label_localized(crate::i18n::Language::current())
    }
}

/// Provenance of a managed Skill in `preen.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SkillSource {
    Local {
        path: String,
    },
    Git {
        repo: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subpath: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        git_ref: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    #[serde(rename = "external_dir", alias = "externaldir", alias = "external-dir")]
    ExternalDir {
        source_id: String,
        rel_path: String,
    },
}

impl SkillSource {
    pub fn local_path(&self) -> Option<&str> {
        match self {
            Self::Local { path } => Some(path.as_str()),
            Self::Git { .. } | Self::ExternalDir { .. } => None,
        }
    }

    pub const fn is_git(&self) -> bool {
        matches!(self, Self::Git { .. })
    }

    pub const fn is_external_dir(&self) -> bool {
        matches!(self, Self::ExternalDir { .. })
    }
}

/// Kind of user-configured external Skill directory source.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSourceDirKind {
    #[default]
    Directory,
    ProjectWorkspace,
}

/// User-configured external Skill directory persisted in `preen.toml` (`[[skill_sources]]`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillSourceDirConfig {
    pub id: String,
    pub label: String,
    pub path: String,
    #[serde(default)]
    pub kind: SkillSourceDirKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default = "default_max_depth")]
    pub max_depth: u8,
}

/// Deployment target for a managed Skill: either cross-agent universal `~/.agents/skills` or a
/// specific Agent's native `skills/` directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "agent", rename_all = "snake_case")]
pub enum SkillTarget {
    Universal,
    Agent(AgentId),
}

impl SkillTarget {
    pub fn ledger_key(self) -> String {
        match self {
            Self::Universal => "universal".to_string(),
            Self::Agent(agent) => agent.as_str().to_string(),
        }
    }
}

/// Drift classification for a deployed Skill mount on a target directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MountDriftStatus {
    Synced,
    Missing,
    BrokenSymlink,
    StaleCopy,
    Retargeted,
    UnmanagedCollision,
    OrphanMount,
    InheritedViaUniversal,
}

impl MountDriftStatus {
    pub const fn needs_attention(self) -> bool {
        !matches!(self, Self::Synced | Self::InheritedViaUniversal)
    }
}

/// Detailed ledger record for a Preen-managed Skill mount inside `state.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ManagedMountRecord {
    pub mount_kind: AppliedMountKind,
    pub source_dir: PathBuf,
    pub content_hash: String,
    pub updated_at: DateTime<Utc>,
}

/// Declarative Skill entry persisted in `[skills.<id>]` inside `preen.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub source: SkillSource,
    #[serde(default)]
    pub agents: BTreeSet<AgentId>,
    #[serde(default)]
    pub universal: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Runtime-inspected view of a Skill directory (`SKILL.md` frontmatter, body, and files).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SkillInspection {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub agents: BTreeSet<AgentId>,
    pub resolved_dir: PathBuf,
    pub exists_on_disk: bool,
    pub markdown_body: String,
    pub ancillary_files: Vec<String>,
    pub source_kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_subpath: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_commit: Option<String>,
}

/// Transport protocol for a managed MCP server.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    #[default]
    Stdio,
    Http,
    Sse,
}

impl McpTransport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::Http => "http",
            Self::Sse => "sse",
        }
    }

    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Stdio => "Stdio",
            Self::Http => "Streamable HTTP",
            Self::Sse => "HTTP SSE",
        }
    }
}

impl FromStr for McpTransport {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stdio" => Ok(Self::Stdio),
            "http" | "streamable-http" | "streamable_http" | "streamablehttp" => Ok(Self::Http),
            "sse" => Ok(Self::Sse),
            other => bail!("不支持的 MCP 传输类型 `{other}`（可选：stdio, http, sse）"),
        }
    }
}

/// Normalized semantic fingerprint of an MCP server definition used for cross-agent deduplication
/// and conflict detection regardless of per-agent env placeholder syntax differences.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpSemanticSignature {
    pub transport: McpTransport,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
}

/// Declarative MCP server entry persisted in `[mcp_servers.<id>]` inside `preen.toml`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct McpServerEntry {
    #[serde(default)]
    pub transport: McpTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub agents: BTreeSet<AgentId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl McpServerEntry {
    /// Concise single-line human summary for L2 two-line list rows, localized for `lang`.
    pub fn endpoint_summary_localized(&self, lang: crate::i18n::Language) -> String {
        let c = lang.catalog();
        match self.transport {
            McpTransport::Stdio => {
                let cmd = self.command.as_deref().unwrap_or(c.mcp_missing_command);
                if self.args.is_empty() {
                    cmd.to_string()
                } else {
                    format!("{cmd} {}", self.args.join(" "))
                }
            }
            McpTransport::Http | McpTransport::Sse => self
                .url
                .clone()
                .unwrap_or_else(|| c.mcp_missing_url.to_string()),
        }
    }

    /// Concise single-line human summary for L2 two-line list rows.
    pub fn endpoint_summary(&self) -> String {
        self.endpoint_summary_localized(crate::i18n::Language::current())
    }

    /// Computes a canonicalized signature normalizing env placeholders (`${VAR}`/`{env:VAR}` ->
    /// `${env:VAR}`), trimming command/URL whitespace, and ignoring `agents`/`description` metadata.
    pub fn semantic_signature(&self) -> McpSemanticSignature {
        match self.transport {
            McpTransport::Stdio => McpSemanticSignature {
                transport: McpTransport::Stdio,
                command: self
                    .command
                    .as_deref()
                    .map(|c| normalize_env_placeholders(c.trim())),
                args: self
                    .args
                    .iter()
                    .map(|a| normalize_env_placeholders(a))
                    .collect(),
                env: self
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), normalize_env_placeholders(v)))
                    .collect(),
                url: None,
                headers: BTreeMap::new(),
            },
            McpTransport::Http | McpTransport::Sse => McpSemanticSignature {
                transport: self.transport,
                command: None,
                args: Vec::new(),
                env: BTreeMap::new(),
                url: self
                    .url
                    .as_deref()
                    .map(|u| normalize_env_placeholders(u.trim())),
                headers: self
                    .headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.trim().to_ascii_lowercase(),
                            normalize_env_placeholders(v.trim()),
                        )
                    })
                    .collect(),
            },
        }
    }

    /// Compares semantic equivalence on `agent`, accounting for clients whose native config schema
    /// unifies Streamable HTTP and SSE into a single remote transport (`OpenCode` `"type": "remote"`).
    pub fn matches_for_agent(&self, other: &Self, agent: AgentId) -> bool {
        let a = self.semantic_signature();
        let b = other.semantic_signature();
        if a == b {
            return true;
        }
        if matches!(agent, AgentId::OpenCode)
            && matches!(a.transport, McpTransport::Http | McpTransport::Sse)
            && matches!(b.transport, McpTransport::Http | McpTransport::Sse)
        {
            return a.url == b.url && a.headers == b.headers;
        }
        false
    }

    pub fn validate(&self) -> Result<()> {
        match self.transport {
            McpTransport::Stdio => {
                let cmd = self.command.as_deref().unwrap_or("").trim();
                if cmd.is_empty() {
                    bail!("Stdio MCP 服务必须填写启动命令（command）");
                }
            }
            McpTransport::Http | McpTransport::Sse => {
                let url = self.url.as_deref().unwrap_or("").trim();
                if url.is_empty() || (!url.starts_with("http://") && !url.starts_with("https://")) {
                    bail!("HTTP / SSE MCP 服务必须填写以 http:// 或 https:// 开头的 URL");
                }
            }
        }
        Ok(())
    }
}

/// Drift classification for a managed MCP server inside a host Agent config.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpDriftKind {
    MissingInAgent,
    ModifiedExternally,
    DisabledExternally,
    UnsupportedTransport,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct McpDriftItem {
    pub server_id: String,
    pub kind: McpDriftKind,
    pub detail: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillDriftItem {
    pub skill_id: String,
    pub status: MountDriftStatus,
    pub detail: String,
}

/// Conflict resolution policy during automatic import & cross-agent sync.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConflictStrategy {
    /// Leave divergent external definitions untouched and report them (safest default).
    #[default]
    Skip,
    /// Import divergent external definitions under `<id>-<agent-alias>` so both survive.
    RenameWithSuffix,
    /// Overwrite the conflicting Agent entry with Preen's managed definition.
    PreferPreen,
    /// Update Preen's definition from the incoming Agent definition.
    PreferAgent,
}

impl FromStr for ConflictStrategy {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "skip" => Ok(Self::Skip),
            "rename" | "rename-with-suffix" | "suffix" => Ok(Self::RenameWithSuffix),
            "prefer-preen" | "preen" => Ok(Self::PreferPreen),
            "prefer-agent" | "agent" => Ok(Self::PreferAgent),
            other => bail!(
                "不支持的冲突策略 `{other}`（可选：skip, rename, prefer-preen, prefer-agent）"
            ),
        }
    }
}

/// Target Agent scope for Auto-Configure / Sync operations.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "agents", rename_all = "snake_case")]
pub enum AgentScope {
    #[default]
    DetectedOnly,
    All,
    Selected(BTreeSet<AgentId>),
}

/// Options governing `plan_auto_configure` and `execute_auto_configure`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AutoConfigureOptions {
    #[serde(default)]
    pub scope: AgentScope,
    #[serde(default = "default_true")]
    pub import_unmanaged_mcps: bool,
    #[serde(default = "default_true")]
    pub import_unmanaged_skills: bool,
    /// When `true`, distributes managed Skills & MCPs across all detected capable Agents.
    /// When `false` (`QuickSync`), only imports unmanaged assets and repairs existing bindings.
    #[serde(default)]
    pub sync_to_detected_agents: bool,
    #[serde(default = "default_true")]
    pub repair_drift: bool,
    #[serde(default)]
    pub include_disabled_mcps: bool,
    #[serde(default)]
    pub conflict_strategy: ConflictStrategy,
    #[serde(default)]
    pub dry_run: bool,
}

impl Default for AutoConfigureOptions {
    fn default() -> Self {
        Self::quick_sync()
    }
}

impl AutoConfigureOptions {
    /// Safe non-destructive default: import unmanaged assets + repair drift on existing bindings.
    pub fn quick_sync() -> Self {
        Self {
            scope: AgentScope::DetectedOnly,
            import_unmanaged_mcps: true,
            import_unmanaged_skills: true,
            sync_to_detected_agents: false,
            repair_drift: true,
            include_disabled_mcps: false,
            conflict_strategy: ConflictStrategy::Skip,
            dry_run: false,
        }
    }

    /// Full fan-out mode: import + repair + distribute managed assets to all detected capable Agents.
    pub fn distribute() -> Self {
        Self {
            sync_to_detected_agents: true,
            ..Self::quick_sync()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoConfigAssetKind {
    Skill,
    Mcp,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AutoConfigConflict {
    pub kind: AutoConfigAssetKind,
    pub id: String,
    pub agent: AgentId,
    #[serde(default, skip_serializing_if = "is_false")]
    pub universal_target: bool,
    pub existing_summary: String,
    pub incoming_summary: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlannedActionKind {
    ImportSkill,
    ImportMcp,
    AttachSkillAgent,
    AttachMcpAgent,
    MountSkill,
    UpsertMcp,
    RepairSkillMount,
    RepairMcp,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedAction {
    pub kind: PlannedActionKind,
    pub id: String,
    pub agent: AgentId,
    #[serde(default, skip_serializing_if = "is_false")]
    pub universal_target: bool,
    pub detail: String,
}

/// Pure dry-run preview produced by `plan_auto_configure`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AutoConfigurePlan {
    pub dry_run: bool,
    pub actions: Vec<PlannedAction>,
    pub conflicts: Vec<AutoConfigConflict>,
    pub warnings: Vec<String>,
    pub affected_agents: BTreeSet<AgentId>,
}

/// Execution summary produced by `execute_auto_configure`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AutoConfigureReport {
    pub dry_run: bool,
    pub imported_skills: Vec<String>,
    pub imported_mcps: Vec<String>,
    pub synced_skills: usize,
    pub synced_mcps: usize,
    pub repaired_items: usize,
    pub skipped_conflicts: Vec<AutoConfigConflict>,
    pub warnings: Vec<String>,
    pub backups_created: Vec<PathBuf>,
    pub plan: AutoConfigurePlan,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProbedToolInfo {
    pub name: String,
    pub description: String,
    pub estimated_tokens: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct McpProbeReport {
    pub server_id: String,
    pub transport: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub protocol_version: Option<String>,
    pub server_name: Option<String>,
    pub tools: Vec<ProbedToolInfo>,
    pub estimated_tokens: usize,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_capabilities_and_detected_list_parsing() {
        assert_eq!(AgentId::ALL.len(), 17);
        assert!(!AgentId::ClaudeDesktop.supports_skills());
        assert!(!AgentId::Zed.supports_skills());
        assert!(!AgentId::Codex.supports_sse());
        assert!(!AgentId::Antigravity.supports_sse());
        assert!(AgentId::KimiCli.supports_sse());
        assert!(AgentId::KimiCli.supports_http());
        assert!(AgentId::KimiCli.supports_skills());
        assert!(AgentId::KimiCli.supports_universal_skills());
        assert!(!AgentId::Pi.supports_sse());
        assert!(AgentId::Omp.supports_sse());
        assert!(AgentId::Omp.supports_skills());
        assert!(AgentId::Pi.supports_skills());
        assert!(AgentId::VsCodeCopilot.supports_skills());
        assert!(AgentId::RooCode.supports_mcp());
        assert_eq!("oh-my-pi".parse::<AgentId>().unwrap(), AgentId::Omp);
        assert_eq!("pi-coding-agent".parse::<AgentId>().unwrap(), AgentId::Pi);
        assert_eq!("kimi".parse::<AgentId>().unwrap(), AgentId::KimiCli);
        assert_eq!("kimi-cli".parse::<AgentId>().unwrap(), AgentId::KimiCli);
        assert_eq!("kimi-code".parse::<AgentId>().unwrap(), AgentId::KimiCli);
        assert_eq!(
            "kimi-code-cli".parse::<AgentId>().unwrap(),
            AgentId::KimiCli
        );
        assert_eq!(AgentId::KimiCli.as_str(), "kimi-cli");
        assert_eq!(AgentId::KimiCli.short_alias(), "kimi");

        let detected: BTreeSet<AgentId> =
            [AgentId::ClaudeCode, AgentId::Cursor].into_iter().collect();
        let parsed = AgentId::parse_list_with_detected("detected,zed", &detected).unwrap();
        assert_eq!(
            parsed,
            vec![AgentId::ClaudeCode, AgentId::Cursor, AgentId::Zed]
        );
    }

    #[test]
    fn mcp_semantic_signature_normalizes_agent_env_syntaxes() {
        let claude = McpServerEntry {
            transport: McpTransport::Http,
            url: Some("https://mcp.example.com/mcp ".into()),
            headers: BTreeMap::from([("Authorization".into(), "Bearer ${API_TOKEN}".into())]),
            ..Default::default()
        };
        let opencode = McpServerEntry {
            transport: McpTransport::Http,
            url: Some("https://mcp.example.com/mcp".into()),
            headers: BTreeMap::from([("authorization".into(), "Bearer {env:API_TOKEN}".into())]),
            ..Default::default()
        };
        let cursor = McpServerEntry {
            transport: McpTransport::Http,
            url: Some("https://mcp.example.com/mcp".into()),
            headers: BTreeMap::from([("Authorization".into(), "Bearer ${env:API_TOKEN}".into())]),
            ..Default::default()
        };
        assert_eq!(claude.semantic_signature(), opencode.semantic_signature());
        assert_eq!(opencode.semantic_signature(), cursor.semantic_signature());
    }
}
