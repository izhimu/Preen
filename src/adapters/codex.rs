//! Codex CLI adapter (`~/.codex/config.toml` via `toml_edit` comment-preserving AST & `~/.codex/skills/`).

use std::{collections::BTreeMap, fs, path::PathBuf};

use anyhow::{Context, Result};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use super::AgentAdapter;
use crate::{
    core::model::{AgentId, McpServerEntry, McpTransport},
    platform::{PreenPaths, atomic_write_with_backup},
};

pub struct CodexAdapter;

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> AgentId {
        AgentId::Codex
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".codex").join("config.toml")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> PathBuf {
        paths.home_dir.join(".codex").join("skills")
    }

    fn read_mcp_servers(&self, paths: &PreenPaths) -> Result<BTreeMap<String, McpServerEntry>> {
        let cfg_path = self.config_path(paths);
        if !cfg_path.exists() {
            return Ok(BTreeMap::new());
        }
        let raw = fs::read_to_string(&cfg_path)
            .with_context(|| format!("读取 Codex 配置失败：{}", cfg_path.display()))?;
        if raw.trim().is_empty() {
            return Ok(BTreeMap::new());
        }
        let doc: DocumentMut = raw
            .parse()
            .with_context(|| format!("解析 Codex TOML 配置失败：{}", cfg_path.display()))?;

        let mut out = BTreeMap::new();
        let Some(servers_item) = doc.get("mcp_servers") else {
            return Ok(out);
        };
        let Some(servers_tbl) = servers_item.as_table_like() else {
            return Ok(out);
        };

        for (name, item) in servers_tbl.iter() {
            let Some(tbl) = item.as_table_like() else {
                continue;
            };
            let command = tbl.get("command").and_then(Item::as_str).map(ToOwned::to_owned);
            let url = tbl.get("url").and_then(Item::as_str).map(ToOwned::to_owned);
            let explicit_type = tbl.get("type").and_then(Item::as_str);

            let transport = match explicit_type {
                Some("sse") => McpTransport::Sse,
                Some("http" | "streamable-http") => McpTransport::Http,
                Some("stdio") => McpTransport::Stdio,
                _ if url.is_some() => {
                    if url.as_deref().is_some_and(|u| u.ends_with("/sse")) {
                        McpTransport::Sse
                    } else {
                        McpTransport::Http
                    }
                }
                _ if command.is_some() => McpTransport::Stdio,
                _ => continue,
            };

            let args = tbl
                .get("args")
                .and_then(Item::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(TomlValue::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();

            let env = extract_toml_string_map(tbl.get("env"));
            let mut headers = extract_toml_string_map(tbl.get("http_headers"));
            if headers.is_empty() {
                headers = extract_toml_string_map(tbl.get("headers"));
            }

            out.insert(
                name.to_owned(),
                McpServerEntry {
                    transport,
                    command,
                    args,
                    env,
                    url,
                    headers,
                    agents: Default::default(),
                    description: None,
                },
            );
        }
        Ok(out)
    }

    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()> {
        let cfg_path = self.config_path(paths);
        if entry.is_none() && !cfg_path.exists() {
            return Ok(());
        }

        let mut doc: DocumentMut = if cfg_path.exists() {
            let raw = fs::read_to_string(&cfg_path)
                .with_context(|| format!("读取 Codex 配置失败：{}", cfg_path.display()))?;
            raw.parse().with_context(|| {
                format!(
                    "解析 Codex TOML 失败（为保护原注释与手写项已中止写入）：{}",
                    cfg_path.display()
                )
            })?
        } else {
            DocumentMut::new()
        };

        match entry {
            Some(spec) => {
                if !doc.contains_key("mcp_servers") {
                    let mut parent = Table::new();
                    parent.set_implicit(true);
                    doc.insert("mcp_servers", Item::Table(parent));
                }
                let servers_tbl = doc["mcp_servers"]
                    .as_table_mut()
                    .context("Codex 配置中的 `mcp_servers` 不是 TOML Table")?;
                servers_tbl.set_implicit(true);

                let mut sub = Table::new();
                match spec.transport {
                    McpTransport::Stdio => {
                        if let Some(cmd) = &spec.command {
                            sub.insert("command", toml_edit::value(cmd.as_str()));
                        }
                        if !spec.args.is_empty() {
                            let mut arr = Array::new();
                            for arg in &spec.args {
                                arr.push(arg.as_str());
                            }
                            sub.insert("args", Item::Value(TomlValue::Array(arr)));
                        }
                        if !spec.env.is_empty() {
                            let mut env_inline = InlineTable::new();
                            for (k, v) in &spec.env {
                                env_inline.insert(k, TomlValue::from(v.as_str()));
                            }
                            sub.insert("env", Item::Value(TomlValue::InlineTable(env_inline)));
                        }
                    }
                    McpTransport::Http | McpTransport::Sse => {
                        if let Some(url) = &spec.url {
                            sub.insert("url", toml_edit::value(url.as_str()));
                        }
                        if spec.transport == McpTransport::Sse {
                            sub.insert("type", toml_edit::value("sse"));
                        }
                        if !spec.headers.is_empty() {
                            let mut hdr_inline = InlineTable::new();
                            for (k, v) in &spec.headers {
                                hdr_inline.insert(k, TomlValue::from(v.as_str()));
                            }
                            sub.insert(
                                "http_headers",
                                Item::Value(TomlValue::InlineTable(hdr_inline)),
                            );
                        }
                    }
                }
                servers_tbl.insert(server_id, Item::Table(sub));
            }
            None => {
                let mut removed = false;
                if let Some(servers_tbl) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut)
                {
                    removed = servers_tbl.remove(server_id).is_some();
                }
                if !removed {
                    return Ok(());
                }
            }
        }

        let mut rendered = doc.to_string();
        if !rendered.is_empty() && !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        atomic_write_with_backup(
            &cfg_path,
            &rendered,
            &paths.agent_backup_dir(self.id()),
            backup_retention,
        )?;
        Ok(())
    }
}

fn extract_toml_string_map(item: Option<&Item>) -> BTreeMap<String, String> {
    let Some(tbl) = item.and_then(Item::as_table_like) else {
        return BTreeMap::new();
    };
    tbl.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.to_owned(), s.to_owned())))
        .collect()
}
