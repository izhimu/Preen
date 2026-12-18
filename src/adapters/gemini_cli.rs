//! Gemini CLI adapter (`~/.gemini/settings.json` & `~/.gemini/skills/`, honoring `$GEMINI_CLI_HOME`).
//!
//! Uses `httpUrl` for Streamable HTTP and `url` for SSE (regardless of `/sse` suffix), translates
//! env placeholders to Gemini's native `${VAR}` syntax, and avoids colliding with Antigravity on
//! bare `~/.gemini/`.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::Result;

use super::{
    AgentAdapter,
    json_util::{
        DisabledFieldStyle, JsonMcpSchema, JsonTransportWriteStyle, ReadMcpServer,
        mutate_json_mcp_server_with_schema, read_json_mcp_servers_with_schema,
        resolve_adapter_detection,
    },
};
use crate::{
    core::model::{AgentId, DetectionStatus, McpServerEntry},
    platform::PreenPaths,
    secret::EnvVarSyntax,
};

pub struct GeminiCliAdapter;

const GEMINI_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::DollarBrace,
    prefer_gemini_http_url: true,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::Gemini,
};

impl GeminiCliAdapter {
    fn gemini_dir(paths: &PreenPaths) -> PathBuf {
        paths
            .env_override("GEMINI_CLI_HOME")
            .map(|h| PathBuf::from(h).join(".gemini"))
            .unwrap_or_else(|| paths.home_dir.join(".gemini"))
    }
}

impl AgentAdapter for GeminiCliAdapter {
    fn id(&self) -> AgentId {
        AgentId::GeminiCli
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::gemini_dir(paths).join("settings.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::gemini_dir(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".gemini/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let dir = Self::gemini_dir(paths);
        // Check Gemini CLI's own files specifically so Antigravity (`~/.gemini/antigravity` or
        // `~/.gemini/config`) does not falsely trigger Gemini CLI detection.
        let configured = dir.join("settings.json").exists() || dir.join("skills").exists();
        resolve_adapter_detection(paths, self.id(), configured, false)
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &GEMINI_SCHEMA)
    }

    fn upsert_or_remove_mcp(
        &self,
        paths: &PreenPaths,
        server_id: &str,
        entry: Option<&McpServerEntry>,
        backup_retention: usize,
    ) -> Result<()> {
        mutate_json_mcp_server_with_schema(
            &self.config_path(paths),
            &paths.agent_backup_dir(self.id()),
            backup_retention,
            server_id,
            entry,
            &GEMINI_SCHEMA,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::McpTransport;
    use std::fs;

    #[test]
    fn gemini_distinguishes_http_url_from_sse_url_without_sse_suffix() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let cfg = GeminiCliAdapter.config_path(&paths);
        fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        fs::write(
            &cfg,
            r#"{
  "mcpServers": {
    "stream-http": { "httpUrl": "https://api.example.com/mcp", "headers": { "Authorization": "Bearer ${API_KEY}" } },
    "events-sse": { "url": "https://api.example.com/events" }
  }
}"#,
        )
        .unwrap();

        let parsed = GeminiCliAdapter.read_mcp_servers(&paths).unwrap();
        assert_eq!(parsed["stream-http"].transport, McpTransport::Http);
        assert_eq!(
            parsed["stream-http"].headers["Authorization"],
            "Bearer ${env:API_KEY}"
        );
        assert_eq!(parsed["events-sse"].transport, McpTransport::Sse);

        // Re-upserting SSE preserves `url` instead of rewriting as `httpUrl`
        GeminiCliAdapter
            .upsert_or_remove_mcp(&paths, "events-sse", Some(&parsed["events-sse"]), 5)
            .unwrap();
        let raw = fs::read_to_string(&cfg).unwrap();
        assert!(raw.contains("\"url\": \"https://api.example.com/events\""));
    }
}
