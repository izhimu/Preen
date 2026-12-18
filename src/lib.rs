//! `preen` — Local AI Skills (`~/.agents/skills`), MCP servers, 21-Agent lifecycle & storage
//! manager, zero-daemon Provider/Model quota router, and deterministic Stage DAG workflow
//! transpiler across 16 mainstream AI coding clients, with GPUI desktop workbench & `--json` CLI.

#![cfg_attr(not(windows), forbid(unsafe_code))]
#![cfg_attr(windows, deny(unsafe_code))]

pub mod adapters;
pub mod cli;
pub mod core;
#[cfg(feature = "gui")]
pub mod gui;
pub mod i18n;
pub mod platform;
pub mod secret;
pub mod update;
