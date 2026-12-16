//! Domain models for Preen: supported AI coding Agents, Skill entries, MCP server definitions,
//! mount policies, and on-demand MCP handshake / Token estimation reports.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::PathBuf,
    str::FromStr,
};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// Supported local AI coding Agents managed by Preen.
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
    #[serde(rename = "cline")]
    Cline,
}

impl AgentId {
    pub const ALL: [Self; 7] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::GeminiCli,
        Self::Cursor,
        Self::Windsurf,
        Self::OpenCode,
        Self::Cline,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::OpenCode => "opencode",
            Self::Cline => "cline",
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
            Self::Cline => "cline",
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
            Self::Cline => "Cline (VS Code)",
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
            Self::Cline => "VS Code cline_mcp_settings.json · ~/.cline/skills/",
        }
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
                "请至少指定一个目标 Agent（claude, codex, gemini, cursor, windsurf, opencode, cline 或 all）"
            );
        }
        Ok(set)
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
            "cline" | "claude-dev" => Ok(Self::Cline),
            other => bail!(
                "不支持的 Agent 标识 `{other}`（可选：claude-code, codex, gemini-cli, cursor, windsurf, opencode, cline）"
            ),
        }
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
    pub const fn label(self) -> &'static str {
        match self {
            Self::SymlinkPreferred => "符号链接优先（Windows 无权限回退复制）",
            Self::CopyOnly => "原子目录复制",
        }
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
}

impl SkillSource {
    pub fn local_path(&self) -> Option<&str> {
        match self {
            Self::Local { path } => Some(path.as_str()),
            Self::Git { .. } => None,
        }
    }

    pub const fn is_git(&self) -> bool {
        matches!(self, Self::Git { .. })
    }
}

/// Declarative Skill entry persisted in `[skills.<id>]` inside `preen.toml`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub source: SkillSource,
    #[serde(default)]
    pub agents: BTreeSet<AgentId>,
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
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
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
            "http" | "streamable-http" | "streamable_http" => Ok(Self::Http),
            "sse" => Ok(Self::Sse),
            other => bail!("不支持的 MCP 传输类型 `{other}`（可选：stdio, http, sse）"),
        }
    }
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
    /// Concise single-line human summary for L2 two-line list rows.
    pub fn endpoint_summary(&self) -> String {
        match self.transport {
            McpTransport::Stdio => {
                let cmd = self.command.as_deref().unwrap_or("未配置命令");
                if self.args.is_empty() {
                    cmd.to_string()
                } else {
                    format!("{cmd} {}", self.args.join(" "))
                }
            }
            McpTransport::Http | McpTransport::Sse => self
                .url
                .clone()
                .unwrap_or_else(|| "未配置端点 URL".to_string()),
        }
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
