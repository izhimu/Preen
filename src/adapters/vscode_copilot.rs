//! VS Code / GitHub Copilot adapter (`Code/User/mcp.json` using `"servers"` root key + JSONC
//! support + `"inputs"` preservation, and `~/.copilot/skills/`).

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

pub struct VsCodeCopilotAdapter;

const VSCODE_MCP_SCHEMA: JsonMcpSchema = JsonMcpSchema {
    root_key: "servers",
    env_syntax: EnvVarSyntax::DollarEnvBrace,
    prefer_gemini_http_url: false,
    accept_zed_nested_command: false,
    disabled_style: DisabledFieldStyle::None,
    write_style: JsonTransportWriteStyle::VsCodeServers,
};

impl VsCodeCopilotAdapter {
    fn user_dir(paths: &PreenPaths) -> PathBuf {
        let stable = paths.roaming_config_dir().join("Code").join("User");
        if stable.exists() {
            return stable;
        }
        let insiders = paths
            .roaming_config_dir()
            .join("Code - Insiders")
            .join("User");
        if insiders.exists() {
            return insiders;
        }
        stable
    }
}

impl AgentAdapter for VsCodeCopilotAdapter {
    fn id(&self) -> AgentId {
        AgentId::VsCodeCopilot
    }

    fn config_path(&self, paths: &PreenPaths) -> PathBuf {
        Self::user_dir(paths).join("mcp.json")
    }

    fn all_config_paths(&self, paths: &PreenPaths) -> Vec<PathBuf> {
        vec![
            paths
                .roaming_config_dir()
                .join("Code")
                .join("User")
                .join("mcp.json"),
            paths
                .roaming_config_dir()
                .join("Code - Insiders")
                .join("User")
                .join("mcp.json"),
        ]
    }

    fn skills_dir(&self, paths: &PreenPaths) -> Option<PathBuf> {
        Some(paths.home_dir.join(".copilot").join("skills"))
    }

    fn project_skills_rel_dir(&self) -> Option<&'static str> {
        Some(".github/skills")
    }

    fn detection_status(&self, paths: &PreenPaths) -> DetectionStatus {
        let user_dir = Self::user_dir(paths);
        let copilot_dir = paths.home_dir.join(".copilot");
        let configured = user_dir.join("mcp.json").exists() || copilot_dir.join("skills").exists();
        let sandbox_installed = user_dir.join("settings.json").exists() || copilot_dir.exists();
        resolve_adapter_detection(paths, self.id(), configured, sandbox_installed)
    }

    fn read_mcp_servers_detailed(
        &self,
        paths: &PreenPaths,
    ) -> Result<BTreeMap<String, ReadMcpServer>> {
        read_json_mcp_servers_with_schema(&self.config_path(paths), &VSCODE_MCP_SCHEMA)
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
            &VSCODE_MCP_SCHEMA,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::McpTransport;
    use std::fs;

    #[test]
    fn vscode_preserves_inputs_and_writes_servers_with_explicit_type() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PreenPaths::for_root(tmp.path());
        let cfg = VsCodeCopilotAdapter.config_path(&paths);
        fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        fs::write(
            &cfg,
            r#"{
  // VS Code User MCP config
  "inputs": [
    { "type": "promptString", "id": "gh-token", "password": true }
  ],
  "servers": {
    "existing": {
      "type": "http",
      "url": "https://api.githubcopilot.com/mcp/",
      "headers": { "Authorization": "Bearer ${input:gh-token}" },
    },
  },
}"#,
        )
        .unwrap();

        let parsed = VsCodeCopilotAdapter.read_mcp_servers(&paths).unwrap();
        assert_eq!(parsed["existing"].transport, McpTransport::Http);
        assert_eq!(
            parsed["existing"].headers["Authorization"],
            "Bearer ${input:gh-token}"
        );

        let local = McpServerEntry {
            transport: McpTransport::Stdio,
            command: Some("npx".into()),
            args: vec!["-y".into(), "@modelcontextprotocol/server-memory".into()],
            ..Default::default()
        };
        VsCodeCopilotAdapter
            .upsert_or_remove_mcp(&paths, "memory", Some(&local), 5)
            .unwrap();

        let raw = fs::read_to_string(&cfg).unwrap();
        assert!(raw.contains("\"inputs\""));
        assert!(raw.contains("\"servers\""));
        assert!(raw.contains("\"type\": \"stdio\""));
        assert!(raw.contains("${input:gh-token}"));
    }
}
