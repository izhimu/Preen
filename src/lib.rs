//! `preen` — Local AI Skills (`SKILL.md`) and MCP server manager across Claude Code, Codex CLI,
//! Gemini CLI, Cursor, Windsurf, OpenCode, and Cline, with instant non-destructive per-Agent
//! toggles and GPUI desktop workbench.

#![forbid(unsafe_code)]

pub mod adapters;
pub mod cli;
pub mod core;
#[cfg(feature = "gui")]
pub mod gui;
pub mod platform;
pub mod secret;
pub mod update;
