//! Kimi Code CLI 2.11.1 (`@moonshot-ai/kimi-code`, command `kimi`) adapter:
//! - Kimi home: `$KIMI_CODE_HOME` (when unsandboxed), else `~/.kimi-code/`.
//! - MCP config: `<kimi_home>/mcp.json` (`mcpServers` root).
//! - Skills dir: `<kimi_home>/skills/`; extra read dir: universal `~/.agents/skills/`;
//!   project skills dir: `.kimi-code/skills/`.
//! - Supports `stdio`, `http`, and `sse` transports with explicit `"transport"` and `"enabled"`
//!   fields (defaulting bare `url` entries without `transport` to `"http"` per 2.11.1 schema).
//! - Preserves `auth`, `bearerTokenEnvVar`, timeouts, tool filters, and other unmanaged fields.
//! - Uses `EnvVarSyntax::Literal` because Kimi Code 2.11.1 performs no `${...}` interpolation in
//!   `mcp.json`.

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

pub struct KimiCliAdapter;

const KIMI_CLI_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "mcpServers",
    env_syntax: EnvVarSyntax::Literal,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::EnabledBool,
    write_style: JsonTransportWriteStyle::KimiTransport,
};

impl KimiCliAdapter {
    pub fn kimi_home(paths: &PreenPaths) -> PathBuf {
        if let Some(custom) = paths.env_override("KIMI_CODE_HOME") {
            return PathBuf::from(custom);
        }
        paths.home_dir.join(".kimi-code")
    }
}

impl AgentAdapter for KimiCliAdapter {
    fn id(&self) -> AgentId {
        AgentId::KimiCli
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::kimi_home(paths).join("mcp.json")
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(Self::kimi_home(paths).join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".kimi-code/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let kimi_home = Self::kimi_home(paths);
        let configured = kimi_home.join("mcp.json").exists()
            || kimi_home.join("skills").exists()
            || kimi_home.join("config.toml").exists();
        let sandbox_installed = kimi_home.exists();
        resolve_adapter_detection(paths, self.id(), configured, sandbox_installed)
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &KIMI_CLI_SCHEMA)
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
            &KIMI_CLI_SCHEMA,
        )
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Value;

    use super::*;
    use crate::core::model::McpTransport;

    #[test]
    fn kimi_cli_v2_paths_transports_enabled_and_field_preservation() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let adapter = KimiCliAdapter;

        assert_eq!(
            adapter.config_path(&paths),
            paths.home_dir.join(".kimi-code/mcp.json")
        );
        assert_eq!(
            adapter.skills_dir(&paths),
            Some(paths.home_dir.join(".kimi-code/skills"))
        );
        assert_eq!(
            adapter.extra_skill_read_dirs(&paths),
            vec![paths.universal_skills_dir()]
        );
        assert_eq!(adapter.project_skills_rel_dir(), Some(".kimi-code/skills"));
        assert_eq!(adapter.detection_status(&paths), DetectionStatus::NotFound);

        let cfg = adapter.config_path(&paths);
        fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        fs::write(
            &cfg,
            r#"{
  "mcpServers": {
    "linear": {
      "url": "https://mcp.linear.app/mcp",
      "transport": "http",
      "auth": "oauth",
      "bearerTokenEnvVar": "LINEAR_TOKEN",
      "headers": { "X-Literal": "${RAW_KEEP}", "X-Other": "{env:KEEP_TOO}" },
      "startupTimeoutMs": 15000,
      "enabled": true
    },
    "url-defaults-http": {
      "url": "https://example.com/sse"
    },
    "explicit-sse": {
      "url": "https://stream.example.com/events",
      "transport": "sse",
      "enabled": true
    },
    "disabled-local": {
      "transport": "stdio",
      "command": "node",
      "args": ["off.js"],
      "enabled": false
    }
  }
}"#,
        )
        .unwrap();

        assert_eq!(
            adapter.detection_status(&paths),
            DetectionStatus::Configured
        );

        let parsed = adapter.read_mcp_servers_detailed(&paths).unwrap();
        assert_eq!(parsed["linear"].entry.transport, McpTransport::Http);
        assert!(!parsed["linear"].disabled);
        assert_eq!(parsed["linear"].entry.headers["X-Literal"], "${RAW_KEEP}");
        assert_eq!(parsed["linear"].entry.headers["X-Other"], "{env:KEEP_TOO}");
        assert_eq!(
            parsed["url-defaults-http"].entry.transport,
            McpTransport::Http
        );
        assert_eq!(parsed["explicit-sse"].entry.transport, McpTransport::Sse);
        assert!(parsed["disabled-local"].disabled);

        // Update HTTP server: keeps `auth`, `bearerTokenEnvVar`, `startupTimeoutMs`, sets `enabled: true`
        let updated_http = McpServerEntry {
            transport: McpTransport::Http,
            url: Some("https://mcp.linear.app/v2/mcp".into()),
            headers: BTreeMap::from([("Authorization".into(), "Bearer ${env:LINEAR_TOK}".into())]),
            ..Default::default()
        };
        adapter
            .upsert_or_remove_mcp(&paths, "linear", Some(&updated_http), 5)
            .unwrap();
        let after: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        let linear = &after["mcpServers"]["linear"];
        assert_eq!(
            linear["url"].as_str(),
            Some("https://mcp.linear.app/v2/mcp")
        );
        assert_eq!(linear["transport"].as_str(), Some("http"));
        assert_eq!(linear["enabled"].as_bool(), Some(true));
        assert_eq!(linear["auth"].as_str(), Some("oauth"));
        assert_eq!(linear["bearerTokenEnvVar"].as_str(), Some("LINEAR_TOKEN"));
        assert_eq!(linear["startupTimeoutMs"].as_i64(), Some(15000));
        assert_eq!(
            linear["headers"]["Authorization"].as_str(),
            Some("Bearer ${env:LINEAR_TOK}")
        );
        assert!(linear.get("type").is_none());

        // Write SSE server cleanly
        let sse = McpServerEntry {
            transport: McpTransport::Sse,
            url: Some("https://events.example.com/stream".into()),
            ..Default::default()
        };
        adapter
            .upsert_or_remove_mcp(&paths, "new-sse", Some(&sse), 5)
            .unwrap();
        let after_sse: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        let new_sse = &after_sse["mcpServers"]["new-sse"];
        assert_eq!(new_sse["transport"].as_str(), Some("sse"));
        assert_eq!(new_sse["enabled"].as_bool(), Some(true));
        assert_eq!(
            new_sse["url"].as_str(),
            Some("https://events.example.com/stream")
        );

        // Write stdio server: explicit `transport: "stdio"` + `enabled: true`
        let stdio = McpServerEntry {
            transport: McpTransport::Stdio,
            command: Some("npx".into()),
            args: Vec::new(),
            env: BTreeMap::from([("API_KEY".into(), "${env:MY_KEY}".into())]),
            ..Default::default()
        };
        adapter
            .upsert_or_remove_mcp(&paths, "local-tool", Some(&stdio), 5)
            .unwrap();
        let after_stdio: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        let local = &after_stdio["mcpServers"]["local-tool"];
        assert_eq!(local["transport"].as_str(), Some("stdio"));
        assert_eq!(local["enabled"].as_bool(), Some(true));
        assert_eq!(local["command"].as_str(), Some("npx"));
        assert_eq!(local["env"]["API_KEY"].as_str(), Some("${env:MY_KEY}"));
        assert!(local.get("type").is_none());

        // Switching HTTP -> stdio clears `auth`, `bearerTokenEnvVar`, `url`, `headers`
        adapter
            .upsert_or_remove_mcp(&paths, "linear", Some(&stdio), 5)
            .unwrap();
        let after_switch: Value = serde_json::from_str(&fs::read_to_string(&cfg).unwrap()).unwrap();
        let switched = &after_switch["mcpServers"]["linear"];
        assert_eq!(switched["transport"].as_str(), Some("stdio"));
        assert_eq!(switched["command"].as_str(), Some("npx"));
        assert!(switched.get("auth").is_none());
        assert!(switched.get("bearerTokenEnvVar").is_none());
        assert!(switched.get("url").is_none());
        assert!(switched.get("headers").is_none());
        assert_eq!(switched["startupTimeoutMs"].as_i64(), Some(15000));
    }
}
