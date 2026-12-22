//! Codex CLI adapter (`~/.codex/config.toml` via `toml_edit` comment-preserving AST &
//! `~/.codex/skills/`, honoring `$CODEX_HOME`).
//!
//! Respects Codex's strict `deny_unknown_fields` schema:
//! - Never emits an invalid `type` key (Codex infers `stdio` from `command` and Streamable HTTP
//!   from `url`; legacy SSE is unsupported).
//! - Maps `Authorization: Bearer ${env:VAR}` <-> `bearer_token_env_var = "VAR"` and
//!   `Header: ${env:VAR}` <-> `env_http_headers = { Header = "VAR" }`.
//! - Honors `enabled = false` on read and merges keys in-place on write so comments, `cwd`,
//!   `startup_timeout_sec`, `tool_timeout_sec`, `env_vars`, and tool filters survive untouched.

use std::{collections::BTreeMap, fs, path::PathBuf};

use anyhow::{Context, Result};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use super::{
    AgentAdapter,
    json_util::{ReadMcpServer, resolve_adapter_detection},
};
use crate::{
    core::model::{AgentId, DetectionStatus, McpServerEntry, McpTransport},
    platform::{PreenPaths, atomic_write_with_backup},
    secret::{extract_bearer_env_var, extract_pure_env_var, normalize_env_placeholders},
};

pub struct CodexAdapter;

impl CodexAdapter {
    pub fn codex_home(paths: &PreenPaths) -> PathBuf {
        paths
            .env_override("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| paths.home_dir.join(".codex"))
    }

    /// Reads the user's configured default `model = "..."` from `$CODEX_HOME/config.toml` when present.
    pub fn read_configured_default_model(paths: &PreenPaths) -> Option<String> {
        let cfg_path = Self::codex_home(paths).join("config.toml");
        let raw = fs::read_to_string(&cfg_path).ok()?;
        let doc: DocumentMut = raw.parse().ok()?;
        doc.get("model")
            .and_then(Item::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    }

    /// Non-destructively ensures `[projects."<workspace_dir>"].trust_level = "trusted"` is recorded
    /// in `$CODEX_HOME/config.toml` when `config.toml` exists and the project does not already have
    /// an explicit `trust_level` (never overrides `untrusted`, and preserves all comments/formatting).
    pub fn ensure_project_trusted_if_configured(
        paths: &PreenPaths,
        workspace_dir: &std::path::Path,
        backup_retention: usize,
    ) -> Result<bool> {
        let cfg_path = Self::codex_home(paths).join("config.toml");
        if !cfg_path.exists() {
            return Ok(false);
        }
        let raw = fs::read_to_string(&cfg_path)
            .with_context(|| format!("读取 Codex 配置失败：{}", cfg_path.display()))?;
        let mut doc: DocumentMut = raw.parse().with_context(|| {
            format!(
                "解析 Codex TOML 失败（为保护原注释与手写项已跳过项目信任写入）：{}",
                cfg_path.display()
            )
        })?;

        let canonical =
            fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
        let raw_key = workspace_dir.to_string_lossy().into_owned();
        let canon_key = canonical.to_string_lossy().into_owned();
        let mut keys_to_trust = vec![canon_key.clone()];
        if workspace_dir.is_absolute() && raw_key != canon_key {
            keys_to_trust.push(raw_key.clone());
        }

        if let Some(projects_tbl) = doc.get("projects").and_then(Item::as_table_like) {
            // Respect explicit `untrusted` on either the canonical or logical symlink path!
            for candidate in [&canon_key, &raw_key] {
                if let Some(proj_tbl) = projects_tbl.get(candidate).and_then(Item::as_table_like)
                    && proj_tbl
                        .get("trust_level")
                        .and_then(Item::as_str)
                        .is_some_and(|lvl| lvl.eq_ignore_ascii_case("untrusted"))
                {
                    return Ok(false);
                }
            }
            keys_to_trust.retain(|k| {
                projects_tbl
                    .get(k)
                    .and_then(Item::as_table_like)
                    .and_then(|t| t.get("trust_level"))
                    .and_then(Item::as_str)
                    .is_none()
            });
            if keys_to_trust.is_empty() {
                return Ok(false);
            }
        }

        if !doc.contains_key("projects") {
            let mut parent = Table::new();
            parent.set_implicit(true);
            doc.insert("projects", Item::Table(parent));
        }
        let projects_tbl = doc["projects"]
            .as_table_mut()
            .context("Codex 配置中的 `projects` 不是 TOML Table")?;
        projects_tbl.set_implicit(true);

        for key in keys_to_trust {
            let mut proj_entry = Table::new();
            proj_entry.insert("trust_level", toml_edit::value("trusted"));
            projects_tbl.insert(&key, Item::Table(proj_entry));
        }

        let mut rendered = doc.to_string();
        if !rendered.is_empty() && !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        atomic_write_with_backup(
            &cfg_path,
            &rendered,
            &paths.agent_backup_dir(AgentId::Codex),
            backup_retention,
        )?;
        Ok(true)
    }
}

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> AgentId {
        AgentId::Codex
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::codex_home(paths).join("config.toml")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::codex_home(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".codex/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let home = Self::codex_home(paths);
        let configured = home.join("config.toml").exists() || home.join("skills").exists();
        resolve_adapter_detection(paths, self.id(), configured, home.exists())
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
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
            let disabled = tbl.get("enabled").and_then(Item::as_bool) == Some(false)
                || tbl.get("disabled").and_then(Item::as_bool) == Some(true);

            let command = tbl
                .get("command")
                .and_then(Item::as_str)
                .map(normalize_env_placeholders);
            let url = tbl
                .get("url")
                .and_then(Item::as_str)
                .map(normalize_env_placeholders);
            let explicit_type = tbl.get("type").and_then(Item::as_str);

            let transport = match explicit_type {
                Some("sse") => McpTransport::Sse,
                Some("http" | "streamable-http") => McpTransport::Http,
                Some("stdio") => McpTransport::Stdio,
                _ if url.is_some() => McpTransport::Http,
                _ if command.is_some() => McpTransport::Stdio,
                _ => continue,
            };

            let args = tbl
                .get("args")
                .and_then(Item::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(TomlValue::as_str)
                        .map(normalize_env_placeholders)
                        .collect()
                })
                .unwrap_or_default();

            let mut env = extract_toml_string_map(tbl.get("env"));
            if let Some(env_vars) = tbl.get("env_vars").and_then(Item::as_array) {
                for var_val in env_vars.iter().filter_map(TomlValue::as_str) {
                    let var = var_val.trim();
                    if !var.is_empty() {
                        env.entry(var.to_owned())
                            .or_insert_with(|| format!("${{env:{var}}}"));
                    }
                }
            }

            // Merge static `http_headers`, dynamic `env_http_headers`, and `bearer_token_env_var`
            let mut headers = extract_toml_string_map(tbl.get("http_headers"));
            if headers.is_empty() {
                headers = extract_toml_string_map(tbl.get("headers"));
            }
            for (hdr_key, env_var) in extract_toml_string_map(tbl.get("env_http_headers")) {
                let var = env_var.trim();
                if !var.is_empty() {
                    headers.insert(hdr_key, format!("${{env:{var}}}"));
                }
            }
            if let Some(bearer_var) = tbl
                .get("bearer_token_env_var")
                .and_then(Item::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let has_auth = headers
                    .keys()
                    .any(|k| k.eq_ignore_ascii_case("authorization"));
                if !has_auth {
                    headers.insert(
                        "Authorization".to_owned(),
                        format!("Bearer ${{env:{bearer_var}}}"),
                    );
                }
            }

            out.insert(
                name.to_owned(),
                ReadMcpServer {
                    entry: McpServerEntry {
                        transport,
                        command,
                        args,
                        env,
                        url,
                        headers,
                        agents: Default::default(),
                        description: None,
                    },
                    disabled,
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

                // Merge into existing table in-place to preserve user comments & unmanaged keys
                // (`cwd`, `startup_timeout_sec`, `tool_timeout_sec`, `enabled_tools`, `env_vars`).
                if !servers_tbl.contains_key(server_id) || !servers_tbl[server_id].is_table_like() {
                    servers_tbl.insert(server_id, Item::Table(Table::new()));
                } else if let Some(inline) = servers_tbl[server_id].as_inline_table().cloned() {
                    servers_tbl.insert(server_id, Item::Table(inline.into_table()));
                }

                let sub = servers_tbl[server_id]
                    .as_table_mut()
                    .context("无法将 Codex MCP 条目解析为 TOML Table")?;

                // Never emit unknown `type` key (Codex uses `deny_unknown_fields`)
                sub.remove("type");
                sub.remove("headers");
                if sub.get("enabled").and_then(Item::as_bool) == Some(false) {
                    set_toml_key_preserving_decor(sub, "enabled", toml_edit::value(true));
                }

                match spec.transport {
                    McpTransport::Stdio => {
                        sub.remove("url");
                        sub.remove("bearer_token_env_var");
                        sub.remove("http_headers");
                        sub.remove("env_http_headers");

                        if let Some(cmd) = &spec.command {
                            set_toml_key_preserving_decor(
                                sub,
                                "command",
                                toml_edit::value(cmd.as_str()),
                            );
                        } else {
                            sub.remove("command");
                        }
                        if !spec.args.is_empty() {
                            let mut arr = Array::new();
                            for arg in &spec.args {
                                arr.push(arg.as_str());
                            }
                            set_toml_key_preserving_decor(
                                sub,
                                "args",
                                Item::Value(TomlValue::Array(arr)),
                            );
                        } else {
                            sub.remove("args");
                        }
                        let mut passthrough_vars: Vec<String> = Vec::new();
                        let mut static_env: BTreeMap<String, String> = BTreeMap::new();
                        for (k, v) in &spec.env {
                            if let Some(var) = extract_pure_env_var(v)
                                && var == k
                            {
                                passthrough_vars.push(var.to_owned());
                            } else {
                                static_env.insert(k.clone(), v.clone());
                            }
                        }
                        if !passthrough_vars.is_empty() {
                            let mut arr = Array::new();
                            for var in &passthrough_vars {
                                arr.push(var.as_str());
                            }
                            set_toml_key_preserving_decor(
                                sub,
                                "env_vars",
                                Item::Value(TomlValue::Array(arr)),
                            );
                        } else {
                            sub.remove("env_vars");
                        }
                        if !static_env.is_empty() {
                            if let Some(existing_env_tbl) =
                                sub.get_mut("env").and_then(Item::as_table_mut)
                            {
                                let stale: Vec<String> = existing_env_tbl
                                    .iter()
                                    .map(|(k, _)| k.to_owned())
                                    .filter(|k| !static_env.contains_key(k))
                                    .collect();
                                for k in stale {
                                    existing_env_tbl.remove(&k);
                                }
                                for (k, v) in &static_env {
                                    set_toml_key_preserving_decor(
                                        existing_env_tbl,
                                        k,
                                        toml_edit::value(v.as_str()),
                                    );
                                }
                            } else {
                                let mut env_inline = InlineTable::new();
                                for (k, v) in &static_env {
                                    env_inline.insert(k, TomlValue::from(v.as_str()));
                                }
                                set_toml_key_preserving_decor(
                                    sub,
                                    "env",
                                    Item::Value(TomlValue::InlineTable(env_inline)),
                                );
                            }
                        } else {
                            sub.remove("env");
                        }
                    }
                    McpTransport::Http | McpTransport::Sse => {
                        sub.remove("command");
                        sub.remove("args");
                        sub.remove("env");
                        sub.remove("env_vars");

                        if let Some(url) = &spec.url {
                            set_toml_key_preserving_decor(
                                sub,
                                "url",
                                toml_edit::value(url.as_str()),
                            );
                        } else {
                            sub.remove("url");
                        }

                        // Partition headers into Codex's native fields:
                        // - `Authorization: Bearer ${env:VAR}` -> `bearer_token_env_var = "VAR"`
                        // - `Header: ${env:VAR}`               -> `env_http_headers = { Header = "VAR" }`
                        // - Literal headers                    -> `http_headers = { Header = "val" }`
                        let mut bearer_env: Option<String> = None;
                        let mut env_headers = InlineTable::new();
                        let mut static_headers = InlineTable::new();

                        for (k, v) in &spec.headers {
                            if k.eq_ignore_ascii_case("authorization")
                                && let Some(var) = extract_bearer_env_var(v)
                            {
                                bearer_env = Some(var.to_owned());
                            } else if let Some(var) = extract_pure_env_var(v) {
                                env_headers.insert(k, TomlValue::from(var));
                            } else {
                                static_headers.insert(k, TomlValue::from(v.as_str()));
                            }
                        }

                        if let Some(var) = bearer_env {
                            set_toml_key_preserving_decor(
                                sub,
                                "bearer_token_env_var",
                                toml_edit::value(var),
                            );
                        } else {
                            sub.remove("bearer_token_env_var");
                        }
                        if !env_headers.is_empty() {
                            set_toml_key_preserving_decor(
                                sub,
                                "env_http_headers",
                                Item::Value(TomlValue::InlineTable(env_headers)),
                            );
                        } else {
                            sub.remove("env_http_headers");
                        }
                        if !static_headers.is_empty() {
                            set_toml_key_preserving_decor(
                                sub,
                                "http_headers",
                                Item::Value(TomlValue::InlineTable(static_headers)),
                            );
                        } else {
                            sub.remove("http_headers");
                        }
                    }
                }
            }
            None => {
                let mut removed = false;
                if let Some(servers_tbl) =
                    doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut)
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

/// Updates a TOML table key's value in-place when already present so any leading comment decor
/// attached to the key survives untouched.
fn set_toml_key_preserving_decor(tbl: &mut Table, key: &str, mut item: Item) {
    if let Some(existing) = tbl.get_mut(key) {
        if let (Some(old_val), Some(new_val)) = (existing.as_value(), item.as_value_mut()) {
            *new_val.decor_mut() = old_val.decor().clone();
        }
        *existing = item;
    } else {
        tbl.insert(key, item);
    }
}

fn extract_toml_string_map(item: Option<&Item>) -> BTreeMap<String, String> {
    let Some(tbl) = item.and_then(Item::as_table_like) else {
        return BTreeMap::new();
    };
    tbl.iter()
        .filter_map(|(k, v)| {
            v.as_str()
                .map(|s| (k.to_owned(), normalize_env_placeholders(s)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_roundtrips_bearer_token_env_var_env_headers_and_preserves_unmanaged_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let cfg_path = CodexAdapter.config_path(&paths);
        fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        fs::write(
            &cfg_path,
            r#"# Top comment
[mcp_servers.remote]
# Keep intra-table comment
url = "https://old.example.com/mcp"
startup_timeout_sec = 30
enabled_tools = ["search"]

[mcp_servers.off_server]
command = "node"
args = ["off.js"]
enabled = false
"#,
        )
        .unwrap();

        let detailed = CodexAdapter.read_mcp_servers_detailed(&paths).unwrap();
        assert!(!detailed["remote"].disabled);
        assert!(detailed["off_server"].disabled);
        let active = CodexAdapter.read_mcp_servers(&paths).unwrap();
        assert!(!active.contains_key("off_server"));

        let updated = McpServerEntry {
            transport: McpTransport::Http,
            url: Some("https://api.example.com/mcp".into()),
            headers: BTreeMap::from([
                ("Authorization".into(), "Bearer ${env:MY_CODEX_TOK}".into()),
                ("X-Api-Key".into(), "${env:MY_API_KEY}".into()),
                ("X-Static".into(), "plain-val".into()),
            ]),
            ..Default::default()
        };
        CodexAdapter
            .upsert_or_remove_mcp(&paths, "remote", Some(&updated), 5)
            .unwrap();

        let rendered = fs::read_to_string(&cfg_path).unwrap();
        assert!(rendered.contains("# Top comment"));
        assert!(rendered.contains("# Keep intra-table comment"));
        assert!(rendered.contains("startup_timeout_sec = 30"));
        assert!(rendered.contains("enabled_tools = [\"search\"]"));
        assert!(rendered.contains("bearer_token_env_var = \"MY_CODEX_TOK\""));
        assert!(rendered.contains("env_http_headers"));
        assert!(rendered.contains("http_headers"));
        assert!(!rendered.contains("type ="));

        let reread = CodexAdapter.read_mcp_servers(&paths).unwrap();
        let entry = &reread["remote"];
        assert_eq!(entry.headers["Authorization"], "Bearer ${env:MY_CODEX_TOK}");
        assert_eq!(entry.headers["X-Api-Key"], "${env:MY_API_KEY}");
        assert_eq!(entry.headers["X-Static"], "plain-val");
    }

    #[test]
    fn codex_reads_default_model_and_marks_project_trusted_without_overriding_untrusted() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let cfg_path = CodexAdapter.config_path(&paths);
        let proj_a = tmp.path().join("proj-a");
        let proj_b = tmp.path().join("proj-b");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        let canon_b = fs::canonicalize(&proj_b).unwrap();

        fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        fs::write(
            &cfg_path,
            format!(
                "# Keep header comment\nmodel = \"gpt-6.3-astra\"\n\n[projects.{:?}]\ntrust_level = \"untrusted\"\n",
                canon_b.to_string_lossy()
            ),
        )
        .unwrap();

        assert_eq!(
            CodexAdapter::read_configured_default_model(&paths).as_deref(),
            Some("gpt-6.3-astra")
        );

        // First call marks `proj_a` trusted while preserving comments
        assert!(CodexAdapter::ensure_project_trusted_if_configured(&paths, &proj_a, 5).unwrap());
        // Second call is idempotent (no redundant write)
        assert!(!CodexAdapter::ensure_project_trusted_if_configured(&paths, &proj_a, 5).unwrap());
        // Explicit `untrusted` project is strictly respected and never overridden
        assert!(!CodexAdapter::ensure_project_trusted_if_configured(&paths, &proj_b, 5).unwrap());

        #[cfg(unix)]
        {
            // Symlinked workspace records BOTH canonical and logical paths so Codex matches either
            let link_a = tmp.path().join("link-proj-a");
            std::os::unix::fs::symlink(&proj_a, &link_a).unwrap();
            assert!(
                CodexAdapter::ensure_project_trusted_if_configured(&paths, &link_a, 5).unwrap()
            );
            assert!(
                !CodexAdapter::ensure_project_trusted_if_configured(&paths, &link_a, 5).unwrap()
            );
            let raw_after_link = fs::read_to_string(&cfg_path).unwrap();
            assert!(raw_after_link.contains(&*link_a.to_string_lossy()));
        }

        let after = fs::read_to_string(&cfg_path).unwrap();
        assert!(after.contains("# Keep header comment"));
        assert!(after.contains("trust_level = \"untrusted\""));
        assert!(after.contains("trust_level = \"trusted\""));
    }
}
