use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use preen::{
    adapters::{adapter_for, parse_mcp_json_snippet},
    core::{
        apply::{
            auto_configure_or_sync_all, delete_managed_mcp, delete_managed_skill,
            execute_auto_configure, inspect_host_agents, plan_auto_configure, scan_host_agents,
            set_mcp_agents, set_mcp_agents_enabled, set_skill_targets, sync_all_detected,
            upsert_managed_mcp,
        },
        model::{
            AgentId, AutoConfigureOptions, ConflictStrategy, DetectionStatus, McpServerEntry,
            McpTransport, MountDriftStatus, MountPolicy, SkillSourceDirKind, SkillTarget,
        },
        registry::{OwnershipLedger, PreenConfig},
        skill_catalog::build_skill_catalog,
        skill_store::{create_new_skill, validate_skill_dir},
        skill_sync::{detect_skill_drift, reconcile_skill_drift, set_skill_target_enabled},
    },
    platform::{PreenPaths, restore_latest_backup},
};

#[test]
fn cargo_lock_pins_remote_perch_ui_with_zero_local_patch_paths() {
    let lock = fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.lock"))
        .expect("read Cargo.lock");
    assert!(
        lock.contains("git+https://github.com/izhimu/perch-ui.git?rev="),
        "perch-ui must be pinned to remote git rev in Cargo.lock"
    );
    assert!(
        !lock.contains("path+file://"),
        "Cargo.lock must not contain any local path+file:// patches"
    );
}

#[test]
fn all_seventeen_adapters_scan_import_mount_roundtrip_and_backup_restore() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = PreenPaths::for_root(tmp.path());

    // 1. Seed pre-existing handwritten configs across all 17 mainstream Agents
    let claude_cfg = adapter_for(AgentId::ClaudeCode).config_path(&paths);
    fs::create_dir_all(claude_cfg.parent().unwrap()).unwrap();
    fs::write(
        &claude_cfg,
        r#"{
  "numStartups": 19,
  "theme": "dark",
  "mcpServers": {
    "filesystem": {
      "type": "stdio",
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/workspace"]
    },
    "claude-remote": {
      "type": "http",
      "url": "https://claude.example.com/mcp",
      "headers": { "Authorization": "Bearer ${CLAUDE_MCP_TOK}" }
    }
  }
}"#,
    )
    .unwrap();

    let codex_cfg = adapter_for(AgentId::Codex).config_path(&paths);
    fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
    fs::write(
        &codex_cfg,
        r#"# User's handwritten Codex config
model = "gpt-5-codex"

[mcp_servers.filesystem]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/workspace"]
startup_timeout_sec = 25

[mcp_servers.codex-remote]
url = "https://codex.example.com/mcp"
bearer_token_env_var = "CODEX_TOK"

[mcp_servers.codex-remote.env_http_headers]
X-Org = "CODEX_ORG"

[mcp_servers.codex-disabled]
command = "node"
args = ["disabled.js"]
enabled = false

# Keep this comment intact!
[projects."/home/dev/demo"]
trust_level = "trusted"
"#,
    )
    .unwrap();

    let gemini_cfg = adapter_for(AgentId::GeminiCli).config_path(&paths);
    fs::create_dir_all(gemini_cfg.parent().unwrap()).unwrap();
    fs::write(
        &gemini_cfg,
        r#"{
  "selectedAuthType": "oauth-personal",
  "mcpServers": {
    "gemini-docs": {
      "httpUrl": "https://docs.example.com/mcp",
      "headers": { "Authorization": "Bearer ${GEMINI_TOK}" }
    },
    "gemini-events": {
      "url": "https://events.example.com/stream"
    }
  }
}"#,
    )
    .unwrap();

    let cursor_cfg = adapter_for(AgentId::Cursor).config_path(&paths);
    fs::create_dir_all(cursor_cfg.parent().unwrap()).unwrap();
    fs::write(
        &cursor_cfg,
        r#"{
  "mcpServers": {
    "cursor-sse": { "url": "http://127.0.0.1:8788/sse" }
  }
}"#,
    )
    .unwrap();

    let windsurf_cfg = adapter_for(AgentId::Windsurf).config_path(&paths);
    fs::create_dir_all(windsurf_cfg.parent().unwrap()).unwrap();
    fs::write(
        &windsurf_cfg,
        r#"{
  "mcpServers": {
    "windsurf-remote": { "serverUrl": "https://mcp.windsurf.example/mcp" }
  }
}"#,
    )
    .unwrap();

    // OpenCode using `.jsonc` with comments, trailing commas, and `{env:VAR}`
    let opencode_jsonc = paths
        .home_dir
        .join(".config")
        .join("opencode")
        .join("opencode.jsonc");
    fs::create_dir_all(opencode_jsonc.parent().unwrap()).unwrap();
    fs::write(
        &opencode_jsonc,
        r#"{
  // OpenCode JSONC config
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "opencode-local": {
      "type": "local",
      "command": ["uvx", "mcp-server-git"],
      "environment": { "GIT_TOKEN": "{env:OC_GIT_TOK}" },
      "timeout": 9000,
      "enabled": true,
    },
  },
}"#,
    )
    .unwrap();

    // Cline across TWO IDE hosts (VS Code + Cursor) with `autoApprove`
    let cline_vscode = adapter_for(AgentId::Cline).config_path(&paths);
    let cline_cursor = paths
        .roaming_config_dir()
        .join("Cursor")
        .join("User")
        .join("globalStorage")
        .join("saoudrizwan.claude-dev")
        .join("settings")
        .join("cline_mcp_settings.json");
    for p in [&cline_vscode, &cline_cursor] {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
    }
    fs::write(
        &cline_vscode,
        r#"{
  "mcpServers": {
    "cline-http": {
      "type": "streamableHttp",
      "url": "http://127.0.0.1:8900/mcp",
      "autoApprove": ["read_doc"],
      "timeout": 60,
      "disabled": false
    }
  }
}"#,
    )
    .unwrap();
    fs::write(&cline_cursor, r#"{ "mcpServers": {} }"#).unwrap();

    // Antigravity unified `~/.gemini/config/mcp_config.json`
    let agy_cfg = paths
        .home_dir
        .join(".gemini")
        .join("config")
        .join("mcp_config.json");
    fs::create_dir_all(agy_cfg.parent().unwrap()).unwrap();
    fs::write(
        &agy_cfg,
        r#"{
  "mcpServers": {
    "agy-remote": { "url": "https://agy.example.com/mcp" }
  }
}"#,
    )
    .unwrap();

    // Claude Desktop (MCP-only)
    let claude_desktop_cfg = adapter_for(AgentId::ClaudeDesktop).config_path(&paths);
    fs::create_dir_all(claude_desktop_cfg.parent().unwrap()).unwrap();
    fs::write(
        &claude_desktop_cfg,
        r#"{
  "mcpServers": {
    "desktop-sqlite": { "command": "uvx", "args": ["mcp-server-sqlite"] }
  }
}"#,
    )
    .unwrap();

    // VS Code / Copilot JSONC (`servers` + `inputs`)
    let vscode_cfg = adapter_for(AgentId::VsCodeCopilot).config_path(&paths);
    fs::create_dir_all(vscode_cfg.parent().unwrap()).unwrap();
    fs::write(
        &vscode_cfg,
        r#"{
  // VS Code User MCP config
  "inputs": [{ "type": "promptString", "id": "gh-pat", "password": true }],
  "servers": {
    "vscode-github": {
      "type": "http",
      "url": "https://api.githubcopilot.com/mcp/",
      "headers": { "Authorization": "Bearer ${input:gh-pat}" },
    },
  },
}"#,
    )
    .unwrap();

    // Roo Code (`streamable-http` + `alwaysAllow`)
    let roo_cfg = adapter_for(AgentId::RooCode).config_path(&paths);
    fs::create_dir_all(roo_cfg.parent().unwrap()).unwrap();
    fs::write(
        &roo_cfg,
        r#"{
  "mcpServers": {
    "roo-api": {
      "type": "streamable-http",
      "url": "https://roo.example.com/mcp",
      "alwaysAllow": ["search_docs"],
      "disabled": false
    }
  }
}"#,
    )
    .unwrap();

    // Zed JSONC (`context_servers` legacy nested command)
    let zed_cfg = adapter_for(AgentId::Zed).config_path(&paths);
    fs::create_dir_all(zed_cfg.parent().unwrap()).unwrap();
    fs::write(
        &zed_cfg,
        r#"{
  // Zed editor settings
  "theme": "One Dark",
  "context_servers": {
    "zed-fs": {
      "command": { "path": "npx", "args": ["-y", "fs-server"] },
    },
  },
}"#,
    )
    .unwrap();

    // Trae
    let trae_cfg = adapter_for(AgentId::Trae).config_path(&paths);
    fs::create_dir_all(trae_cfg.parent().unwrap()).unwrap();
    fs::write(
        &trae_cfg,
        r#"{
  "mcpServers": {
    "trae-mem": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-memory"] }
  }
}"#,
    )
    .unwrap();

    // Kiro (`${VAR}` + `autoApprove`)
    let kiro_cfg = adapter_for(AgentId::Kiro).config_path(&paths);
    fs::create_dir_all(kiro_cfg.parent().unwrap()).unwrap();
    fs::write(
        &kiro_cfg,
        r#"{
  "mcpServers": {
    "kiro-aws": {
      "url": "https://aws-docs.example.com/mcp",
      "headers": { "Authorization": "Bearer ${KIRO_TOKEN}" },
      "autoApprove": ["read_docs"],
      "disabled": false
    }
  }
}"#,
    )
    .unwrap();

    // Oh My Pi (`~/.omp/agent/mcp.json`, `$schema` + `disabledServers` + bare env var name)
    let omp_cfg = adapter_for(AgentId::Omp).config_path(&paths);
    fs::create_dir_all(omp_cfg.parent().unwrap()).unwrap();
    fs::write(
        &omp_cfg,
        r#"{
  "$schema": "https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/coding-agent/src/config/mcp-schema.json",
  "disabledServers": ["legacy-drop"],
  "mcpServers": {
    "omp-dbx": {
      "command": "uvx",
      "args": ["dbx-mcp"],
      "env": { "DBX_SECRET_KEY": "OMP_DBX_KEY" }
    }
  }
}"#,
    )
    .unwrap();

    // Pi Coding Agent (`~/.pi/agent/mcp.json`, `${VAR}` + `toolExposure`)
    let pi_cfg = adapter_for(AgentId::Pi).config_path(&paths);
    fs::create_dir_all(pi_cfg.parent().unwrap()).unwrap();
    fs::write(
        &pi_cfg,
        r#"{
  "mcpServers": {
    "pi-docs": {
      "url": "https://pi.example.com/mcp",
      "headers": { "Authorization": "Bearer ${PI_DOCS_TOKEN}" },
      "toolExposure": "direct"
    }
  }
}"#,
    )
    .unwrap();

    // Kimi Code CLI 2.11.1 (`~/.kimi-code/mcp.json`, explicit `transport` + `enabled` + `auth`/`bearerTokenEnvVar`)
    let kimi_cfg = adapter_for(AgentId::KimiCli).config_path(&paths);
    fs::create_dir_all(kimi_cfg.parent().unwrap()).unwrap();
    fs::write(
        &kimi_cfg,
        r#"{
  "mcpServers": {
    "kimi-docs": {
      "url": "https://kimi.example.com/mcp",
      "transport": "http",
      "auth": "oauth",
      "bearerTokenEnvVar": "KIMI_DOCS_BEARER",
      "headers": { "Authorization": "Bearer ${env:KIMI_DOCS_TOKEN}" },
      "enabled": true
    },
    "kimi-url-default": {
      "url": "https://kimi.example.com/sse"
    },
    "kimi-local": {
      "transport": "stdio",
      "command": "uvx",
      "args": ["mcp-server-time"],
      "env": { "TZ": "UTC" },
      "enabled": true
    },
    "kimi-disabled": {
      "transport": "stdio",
      "command": "node",
      "args": ["disabled.js"],
      "enabled": false
    }
  }
}"#,
    )
    .unwrap();

    // Seed identical unmanaged skill in Claude Code & Codex
    for agent in [AgentId::ClaudeCode, AgentId::Codex] {
        let skill_dir = adapter_for(agent)
            .skills_dir(&paths)
            .expect("supports skills")
            .join("code-review");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: code-review\ndescription: Unified review checklist\n---\n# Review\nCheck edge cases.\n",
        )
        .unwrap();
    }

    // 2. Scan & deduplicated import across all 17 agents
    let mut config = PreenConfig::default();
    let mut ledger = OwnershipLedger::default();
    let report =
        scan_host_agents(&paths, &mut config, &mut ledger, Some(None)).expect("scan --import");

    assert_eq!(report.agents.len(), 17);
    assert!(
        report
            .agents
            .iter()
            .all(|s| s.detection_status == DetectionStatus::Configured && s.parse_error.is_none()),
        "all 17 seeded agents must be detected without parse errors"
    );

    // `filesystem` deduplicated across Claude + Codex
    let fs_mcp = config.mcp_servers.get("filesystem").expect("filesystem");
    assert!(fs_mcp.agents.contains(&AgentId::ClaudeCode));
    assert!(fs_mcp.agents.contains(&AgentId::Codex));
    // Codex disabled server must NOT have been imported as active
    assert!(!config.mcp_servers.contains_key("codex-disabled"));
    // Codex bearer_token_env_var + env_http_headers normalized to canonical `${env:VAR}`
    let codex_remote = config
        .mcp_servers
        .get("codex-remote")
        .expect("codex-remote");
    assert_eq!(
        codex_remote.headers["Authorization"],
        "Bearer ${env:CODEX_TOK}"
    );
    assert_eq!(codex_remote.headers["X-Org"], "${env:CODEX_ORG}");
    // Gemini CLI `url` without `/sse` correctly identified as SSE!
    assert_eq!(
        config.mcp_servers["gemini-docs"].transport,
        McpTransport::Http
    );
    assert_eq!(
        config.mcp_servers["gemini-events"].transport,
        McpTransport::Sse
    );
    // OpenCode `{env:VAR}` normalized to `${env:VAR}`
    assert_eq!(
        config.mcp_servers["opencode-local"].env["GIT_TOKEN"],
        "${env:OC_GIT_TOK}"
    );
    // All 9 extended agents imported cleanly
    for key in [
        "agy-remote",
        "desktop-sqlite",
        "vscode-github",
        "roo-api",
        "zed-fs",
        "trae-mem",
        "kiro-aws",
        "omp-dbx",
        "pi-docs",
        "kimi-docs",
        "kimi-url-default",
        "kimi-local",
    ] {
        assert!(
            config.mcp_servers.contains_key(key),
            "missing imported MCP `{key}`"
        );
    }
    assert!(!config.mcp_servers.contains_key("kimi-disabled"));
    assert_eq!(
        config.mcp_servers["kiro-aws"].headers["Authorization"],
        "Bearer ${env:KIRO_TOKEN}"
    );
    assert_eq!(
        config.mcp_servers["omp-dbx"].env["DBX_SECRET_KEY"],
        "${env:OMP_DBX_KEY}"
    );
    assert_eq!(
        config.mcp_servers["pi-docs"].headers["Authorization"],
        "Bearer ${env:PI_DOCS_TOKEN}"
    );
    assert_eq!(
        config.mcp_servers["kimi-docs"].transport,
        McpTransport::Http
    );
    assert_eq!(
        config.mcp_servers["kimi-docs"].headers["Authorization"],
        "Bearer ${env:KIMI_DOCS_TOKEN}"
    );
    assert_eq!(
        config.mcp_servers["kimi-url-default"].transport,
        McpTransport::Http
    );
    assert_eq!(
        config.mcp_servers["kimi-local"].transport,
        McpTransport::Stdio
    );
    assert_eq!(config.mcp_servers["zed-fs"].command.as_deref(), Some("npx"));

    // `code-review` deduplicated across ClaudeCode + Codex with zero unmanaged left
    let review_skill = config.skills.get("code-review").expect("code-review");
    assert!(review_skill.agents.contains(&AgentId::ClaudeCode));
    assert!(review_skill.agents.contains(&AgentId::Codex));
    assert_eq!(report.total_unmanaged, 0);

    // 3. Create new skill and mount across Universal + all 14 agents (MCP-only skipped cleanly)
    let (new_skill_id, new_skill_entry) = create_new_skill(
        &paths,
        "rust-audit",
        "Check unsafe blocks and clippy gates",
        "# Audit\nRun cargo clippy.",
        vec!["rust".into()],
    )
    .expect("create_new_skill");
    config.skills.insert(new_skill_id.clone(), new_skill_entry);
    config.save(&paths).unwrap();

    let all_agents: BTreeSet<AgentId> = AgentId::ALL.into_iter().collect();
    let skill_warnings = set_skill_targets(
        &paths,
        &mut config,
        &mut ledger,
        "rust-audit",
        true,
        all_agents.clone(),
    )
    .expect("set_skill_targets");
    assert_eq!(
        skill_warnings.len(),
        2,
        "Claude Desktop and Zed should produce MCP-only skip warnings"
    );
    assert!(
        paths
            .universal_skills_dir()
            .join("rust-audit/SKILL.md")
            .is_file()
    );
    for agent in AgentId::ALL {
        if let Some(dir) = adapter_for(agent).skills_dir(&paths) {
            assert!(
                dir.join("rust-audit/SKILL.md").is_file(),
                "mounted SKILL.md missing for {agent:?}"
            );
        }
    }

    // 4. Upsert HTTP MCP with `${env:API_GW_TOKEN}` across all 17 agents
    let gw_mcp = McpServerEntry {
        transport: McpTransport::Http,
        description: Some("Unified gateway".into()),
        url: Some("http://127.0.0.1:8787/mcp".into()),
        headers: BTreeMap::from([("Authorization".into(), "Bearer ${env:API_GW_TOKEN}".into())]),
        agents: all_agents.clone(),
        ..Default::default()
    };
    upsert_managed_mcp(&paths, &mut config, &mut ledger, "gateway", gw_mcp)
        .expect("upsert gateway across all 17 agents");

    // Verify per-agent schema & env-syntax fidelity + preservation of unmanaged keys
    let codex_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_after.contains("# User's handwritten Codex config"));
    assert!(codex_after.contains("# Keep this comment intact!"));
    assert!(codex_after.contains("bearer_token_env_var = \"API_GW_TOKEN\""));
    assert!(!codex_after.contains("type ="));

    assert!(
        fs::read_to_string(&claude_cfg)
            .unwrap()
            .contains("Bearer ${API_GW_TOKEN}")
    );
    assert!(
        fs::read_to_string(&gemini_cfg)
            .unwrap()
            .contains("\"httpUrl\": \"http://127.0.0.1:8787/mcp\"")
    );
    assert!(
        fs::read_to_string(&gemini_cfg)
            .unwrap()
            .contains("Bearer ${API_GW_TOKEN}")
    );
    assert!(
        fs::read_to_string(&opencode_jsonc)
            .unwrap()
            .contains("Bearer {env:API_GW_TOKEN}")
    );
    assert!(
        fs::read_to_string(&opencode_jsonc)
            .unwrap()
            .contains("\"timeout\": 9000")
    );
    assert!(
        fs::read_to_string(&vscode_cfg)
            .unwrap()
            .contains("\"inputs\"")
    );
    assert!(
        fs::read_to_string(&vscode_cfg)
            .unwrap()
            .contains("\"servers\"")
    );
    assert!(
        fs::read_to_string(&roo_cfg)
            .unwrap()
            .contains("\"streamable-http\"")
    );
    assert!(
        fs::read_to_string(&roo_cfg)
            .unwrap()
            .contains("\"alwaysAllow\"")
    );
    assert!(
        fs::read_to_string(&zed_cfg)
            .unwrap()
            .contains("\"context_servers\"")
    );
    assert!(
        fs::read_to_string(&kiro_cfg)
            .unwrap()
            .contains("Bearer ${API_GW_TOKEN}")
    );
    let omp_after = fs::read_to_string(&omp_cfg).unwrap();
    assert!(omp_after.contains("\"$schema\""));
    assert!(omp_after.contains("\"disabledServers\""));
    assert!(omp_after.contains("!printf 'Bearer %s' \\\"$API_GW_TOKEN\\\""));
    let pi_after = fs::read_to_string(&pi_cfg).unwrap();
    assert!(pi_after.contains("Bearer ${API_GW_TOKEN}"));
    assert!(pi_after.contains("\"toolExposure\": \"direct\""));
    let kimi_after = fs::read_to_string(&kimi_cfg).unwrap();
    assert!(kimi_after.contains("\"transport\": \"http\""));
    assert!(kimi_after.contains("\"enabled\": true"));
    assert!(kimi_after.contains("\"auth\": \"oauth\""));
    assert!(kimi_after.contains("\"bearerTokenEnvVar\": \"KIMI_DOCS_BEARER\""));
    assert!(kimi_after.contains("Bearer ${env:API_GW_TOKEN}"));
    let mut updated_kimi = config.mcp_servers["kimi-docs"].clone();
    updated_kimi.url = Some("https://kimi.example.com/v2/mcp".into());
    upsert_managed_mcp(&paths, &mut config, &mut ledger, "kimi-docs", updated_kimi).unwrap();
    let kimi_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&kimi_cfg).unwrap()).unwrap();
    assert_eq!(
        kimi_json["mcpServers"]["kimi-docs"]["auth"].as_str(),
        Some("oauth")
    );
    assert_eq!(
        kimi_json["mcpServers"]["kimi-docs"]["bearerTokenEnvVar"].as_str(),
        Some("KIMI_DOCS_BEARER")
    );
    assert_eq!(
        kimi_json["mcpServers"]["kimi-docs"]["transport"].as_str(),
        Some("http")
    );
    assert_eq!(
        kimi_json["mcpServers"]["kimi-docs"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(
        fs::read_to_string(&cline_vscode)
            .unwrap()
            .contains("\"autoApprove\"")
    );
    // Multi-IDE Cline sync propagated to Cursor's Cline storage too!
    assert!(
        fs::read_to_string(&cline_cursor)
            .unwrap()
            .contains("\"gateway\"")
    );

    // Re-updating `cline-http` preserves its `autoApprove` and `timeout`
    let mut updated_cline = config.mcp_servers["cline-http"].clone();
    updated_cline.url = Some("http://127.0.0.1:8901/mcp".into());
    upsert_managed_mcp(
        &paths,
        &mut config,
        &mut ledger,
        "cline-http",
        updated_cline,
    )
    .unwrap();
    let cline_after = fs::read_to_string(&cline_vscode).unwrap();
    assert!(cline_after.contains("\"read_doc\""));
    assert!(cline_after.contains("\"timeout\": 60"));

    // 5. SSE capability guard: Codex, Antigravity & Pi skipped cleanly; Kimi Code 2.11.1 supports SSE
    let sse_mcp = McpServerEntry {
        transport: McpTransport::Sse,
        url: Some("https://stream.example.com/events".into()),
        ..Default::default()
    };
    upsert_managed_mcp(&paths, &mut config, &mut ledger, "legacy-sse", sse_mcp).unwrap();
    let sse_warnings = set_mcp_agents(
        &paths,
        &mut config,
        &mut ledger,
        "legacy-sse",
        all_agents.clone(),
    )
    .expect("set_mcp_agents sse");
    assert_eq!(
        sse_warnings.len(),
        3,
        "Codex, Antigravity & Pi should be skipped for SSE"
    );
    assert!(
        !config.mcp_servers["legacy-sse"]
            .agents
            .contains(&AgentId::Codex)
    );
    assert!(
        !config.mcp_servers["legacy-sse"]
            .agents
            .contains(&AgentId::Antigravity)
    );
    assert!(
        !config.mcp_servers["legacy-sse"]
            .agents
            .contains(&AgentId::Pi)
    );
    assert!(
        config.mcp_servers["legacy-sse"]
            .agents
            .contains(&AgentId::KimiCli)
    );
    let kimi_sse_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&kimi_cfg).unwrap()).unwrap();
    assert_eq!(
        kimi_sse_json["mcpServers"]["legacy-sse"]["transport"].as_str(),
        Some("sse")
    );
    assert_eq!(
        kimi_sse_json["mcpServers"]["legacy-sse"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(
        config.mcp_servers["legacy-sse"]
            .agents
            .contains(&AgentId::Omp)
    );
    assert!(
        fs::read_to_string(&gemini_cfg)
            .unwrap()
            .contains("\"url\": \"https://stream.example.com/events\"")
    );

    // Verify bundled skills/preen/SKILL.md passes frontmatter validation
    let bundled_skill_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/preen");
    let parsed_bundled = validate_skill_dir(&bundled_skill_dir).expect("bundled SKILL.md");
    assert_eq!(parsed_bundled.name.as_deref(), Some("preen"));

    // 6. Disable & delete cleanly + verify rolling backup restore
    set_mcp_agents_enabled(
        &paths,
        &mut config,
        &mut ledger,
        "gateway",
        &BTreeSet::from([AgentId::Codex]),
        false,
    )
    .unwrap();
    assert!(!fs::read_to_string(&codex_cfg).unwrap().contains("gateway"));

    delete_managed_mcp(&paths, &mut config, &mut ledger, "gateway").unwrap();
    delete_managed_skill(&paths, &mut config, &mut ledger, "rust-audit", true).unwrap();
    assert!(!paths.universal_skills_dir().join("rust-audit").exists());

    let restored_from = restore_latest_backup(&codex_cfg, &paths.agent_backup_dir(AgentId::Codex))
        .expect("restore latest codex backup");
    assert!(restored_from.is_file());
}

#[test]
fn auto_configure_dry_run_conflict_strategies_and_distribute() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = PreenPaths::for_root(tmp.path());
    paths.ensure_base_dirs().unwrap();

    // Claude & Cursor have divergent `github` MCP and divergent `deploy` skill; Kiro is detected empty
    let claude_cfg = adapter_for(AgentId::ClaudeCode).config_path(&paths);
    fs::create_dir_all(claude_cfg.parent().unwrap()).unwrap();
    fs::write(
        &claude_cfg,
        r#"{ "mcpServers": { "github": { "type": "stdio", "command": "npx", "args": ["-y", "gh-a"] } } }"#,
    )
    .unwrap();

    let cursor_cfg = adapter_for(AgentId::Cursor).config_path(&paths);
    fs::create_dir_all(cursor_cfg.parent().unwrap()).unwrap();
    fs::write(
        &cursor_cfg,
        r#"{ "mcpServers": { "github": { "url": "https://api.githubcopilot.com/mcp/" } } }"#,
    )
    .unwrap();

    let kiro_cfg = adapter_for(AgentId::Kiro).config_path(&paths);
    fs::create_dir_all(kiro_cfg.parent().unwrap()).unwrap();
    fs::write(&kiro_cfg, r#"{ "mcpServers": {} }"#).unwrap();

    let claude_skill = adapter_for(AgentId::ClaudeCode)
        .skills_dir(&paths)
        .unwrap()
        .join("deploy");
    fs::create_dir_all(&claude_skill).unwrap();
    fs::write(
        claude_skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: v1\n---\n# v1\n",
    )
    .unwrap();

    let cursor_skill = adapter_for(AgentId::Cursor)
        .skills_dir(&paths)
        .unwrap()
        .join("deploy");
    fs::create_dir_all(&cursor_skill).unwrap();
    fs::write(
        cursor_skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: v2\n---\n# v2\n",
    )
    .unwrap();

    let mut config = PreenConfig::default();
    let mut ledger = OwnershipLedger::default();

    // 1. Dry-run preview detects 2 conflicts (MCP + Skill) and mutates nothing
    let mut dry_opts = AutoConfigureOptions::quick_sync();
    dry_opts.dry_run = true;
    let plan = plan_auto_configure(&paths, &config, &ledger, &dry_opts).unwrap();
    assert_eq!(plan.conflicts.len(), 2);
    assert!(config.skills.is_empty() && config.mcp_servers.is_empty());

    // 2. QuickSync (`Skip`) imports Claude's assets without clobbering Cursor's divergent copies
    let quick = auto_configure_or_sync_all(&paths, &mut config, &mut ledger).unwrap();
    assert_eq!(quick.imported_skills, vec!["deploy"]);
    assert_eq!(quick.imported_mcps, vec!["github"]);
    assert_eq!(quick.skipped_conflicts.len(), 2);
    assert!(
        !quick.backups_created.is_empty(),
        "standalone skill dir must be backed up"
    );
    assert!(
        fs::read_to_string(cursor_skill.join("SKILL.md"))
            .unwrap()
            .contains("# v2")
    );

    // 3. `RenameWithSuffix` imports Cursor's divergent items cleanly alongside Claude's
    let mut rename_opts = AutoConfigureOptions::quick_sync();
    rename_opts.conflict_strategy = ConflictStrategy::RenameWithSuffix;
    let renamed = execute_auto_configure(&paths, &mut config, &mut ledger, &rename_opts).unwrap();
    assert!(renamed.imported_mcps.contains(&"github-cursor".to_string()));
    assert!(
        renamed
            .imported_skills
            .contains(&"deploy-cursor".to_string())
    );

    // 4. `Distribute` fans out managed assets to detected Kiro, leaving undetected Windsurf untouched
    let dist = sync_all_detected(&paths, &mut config, &mut ledger, false).unwrap();
    assert!(dist.synced_mcps > 0);
    assert!(dist.synced_skills > 0);
    assert!(
        fs::read_to_string(&kiro_cfg)
            .unwrap()
            .contains("\"github\"")
    );
    assert!(
        adapter_for(AgentId::Kiro)
            .skills_dir(&paths)
            .unwrap()
            .join("deploy/SKILL.md")
            .is_file()
    );
    assert!(!adapter_for(AgentId::Windsurf).config_path(&paths).exists());
}

#[test]
fn universal_skills_custom_dirs_copy_only_drift_and_snippet_parser() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = PreenPaths::for_root(tmp.path());
    paths.ensure_base_dirs().unwrap();

    // Custom directory with nested skill
    let custom_root = paths.home_dir.join("my-pack");
    let nested_skill = custom_root.join("ops/db-tune");
    fs::create_dir_all(&nested_skill).unwrap();
    fs::write(
        nested_skill.join("SKILL.md"),
        "---\nname: db-tune\ndescription: Tune postgres indexes\n---\n# DB Tune\n",
    )
    .unwrap();

    // Universal ~/.agents/skills external skill
    let univ_ext = paths.universal_skills_dir().join("shared-lint");
    fs::create_dir_all(&univ_ext).unwrap();
    fs::write(
        univ_ext.join("SKILL.md"),
        "---\nname: shared-lint\ndescription: Universal lint skill\n---\n# Lint\n",
    )
    .unwrap();

    let mut config = PreenConfig::default();
    config.settings.mount_policy = MountPolicy::CopyOnly;
    config
        .add_skill_source(
            &paths,
            "~/my-pack",
            Some("My Pack"),
            SkillSourceDirKind::Directory,
            true,
            3,
        )
        .unwrap();

    let catalog = build_skill_catalog(&paths, &config.skills, &config.skill_sources);
    assert!(
        catalog
            .skills
            .iter()
            .any(|s| s.id == "db-tune" && !s.is_managed)
    );
    assert!(
        catalog
            .skills
            .iter()
            .any(|s| s.id == "shared-lint" && !s.is_managed)
    );

    // Create managed skill and mount under CopyOnly to Codex -> edit source -> detect StaleCopy -> reconcile
    let (sid, entry) = create_new_skill(&paths, "copy-test", "v1", "# v1", Vec::new()).unwrap();
    config.skills.insert(sid.clone(), entry);
    let mut ledger = OwnershipLedger::default();
    set_skill_target_enabled(
        &paths,
        &mut config.skills,
        &config.skill_sources,
        &mut ledger.skill_mounts,
        &mut ledger.managed_skills,
        MountPolicy::CopyOnly,
        &sid,
        SkillTarget::Agent(AgentId::Codex),
        true,
    )
    .unwrap();

    // Mutate source SKILL.md -> drift detector must flag StaleCopy
    fs::write(
        paths.skills_store_dir().join(&sid).join("SKILL.md"),
        "---\nname: copy-test\ndescription: v2\n---\n# v2 updated\n",
    )
    .unwrap();
    let drift = detect_skill_drift(
        &paths,
        &config.skills,
        &config.skill_sources,
        &ledger.skill_mounts,
        &ledger.managed_skills,
    );
    assert_eq!(drift.drifted_count, 1);
    assert_eq!(drift.drifted_items()[0].status, MountDriftStatus::StaleCopy);

    // HostScanReport exposes drift via pending_attention_count
    let scan = inspect_host_agents(&paths, &config, &ledger);
    assert_eq!(scan.total_drifted_skills, 1);
    assert!(scan.pending_attention_count() >= 1);

    // Reconcile repairs stale copy cleanly
    let rec = reconcile_skill_drift(
        &paths,
        &config.skills,
        &config.skill_sources,
        &mut ledger.skill_mounts,
        &mut ledger.managed_skills,
        MountPolicy::CopyOnly,
        Some(&sid),
        false,
    )
    .unwrap();
    assert_eq!(rec.applied_count, 1);
    let after_drift = detect_skill_drift(
        &paths,
        &config.skills,
        &config.skill_sources,
        &ledger.skill_mounts,
        &ledger.managed_skills,
    );
    assert_eq!(after_drift.drifted_count, 0);

    // Multi-schema JSONC snippet parser check
    let snippet = parse_mcp_json_snippet(
        r#"{ /* comment */ "servers": { "demo": { "type": "http", "url": "https://demo.test/mcp", }, } }"#,
    )
    .unwrap();
    assert_eq!(snippet["demo"].transport, McpTransport::Http);
}

#[test]
fn headless_cli_subcommands_work_in_isolated_sandbox() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/preen");
    let data_dir = home.join(".local/share/preen");

    // Seed Claude Code + Codex in isolated sandbox
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".claude.json"),
        r#"{ "mcpServers": { "ctx": { "type": "stdio", "command": "npx", "args": ["-y", "ctx-mcp"] } } }"#,
    )
    .unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "model = \"gpt-5\"\n[mcp_servers.docs]\nurl = \"https://docs.test/mcp\"\n",
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_preen");
    let run_cli = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PREEN_HOME_DIR", &home)
            .env("PREEN_CONFIG_DIR", &cfg_dir)
            .env("PREEN_DATA_DIR", &data_dir)
            .output()
            .expect("run preen cli")
    };

    // 1. `--help` and `--version`
    let help = run_cli(&["--help"]);
    assert!(help.status.success());
    let help_str = String::from_utf8_lossy(&help.stdout);
    for sub in ["scan", "auto", "skill", "mcp", "backup", "doctor", "update"] {
        assert!(help_str.contains(sub), "missing `{sub}` in --help");
    }
    let ver = run_cli(&["--version"]);
    assert!(ver.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ver.stdout).trim(),
        format!("Preen {}", env!("CARGO_PKG_VERSION"))
    );

    // 2. `scan --agent codex --json` filters strictly to Codex even without `--import`
    let scan_codex = run_cli(&["scan", "--agent", "codex", "--json"]);
    assert!(scan_codex.status.success());
    let scan_val: serde_json::Value = serde_json::from_slice(&scan_codex.stdout).unwrap();
    assert_eq!(scan_val["agents"].as_array().unwrap().len(), 1);
    assert_eq!(scan_val["agents"][0]["agent"].as_str(), Some("codex"));

    // 3. `auto --dry-run --json` followed by `auto --json`
    let auto_dry = run_cli(&["auto", "--dry-run", "--json"]);
    assert!(auto_dry.status.success());
    let dry_val: serde_json::Value = serde_json::from_slice(&auto_dry.stdout).unwrap();
    assert_eq!(dry_val["dry_run"].as_bool(), Some(true));
    assert!(!dry_val["plan"]["actions"].as_array().unwrap().is_empty());

    let auto_run = run_cli(&["auto", "--json"]);
    assert!(auto_run.status.success());
    let run_val: serde_json::Value = serde_json::from_slice(&auto_run.stdout).unwrap();
    assert_eq!(run_val["imported_mcps"].as_array().unwrap().len(), 2);

    // 4. `mcp add --agent detected` writes only to detected Claude & Codex
    let mcp_add = run_cli(&[
        "mcp",
        "add",
        "local-mem",
        "--transport",
        "stdio",
        "--command",
        "npx",
        "--args",
        "-y,@modelcontextprotocol/server-memory",
        "--agent",
        "detected",
        "--json",
    ]);
    assert!(
        mcp_add.status.success(),
        "{}",
        String::from_utf8_lossy(&mcp_add.stderr)
    );
    let add_val: serde_json::Value = serde_json::from_slice(&mcp_add.stdout).unwrap();
    let enabled_agents = add_val["agents"].as_array().unwrap();
    assert_eq!(enabled_agents.len(), 2);

    // 5. `backup list` & `backup restore claude`
    let bak_list = run_cli(&["backup", "list", "--json"]);
    assert!(bak_list.status.success());
    let bak_arr: serde_json::Value = serde_json::from_slice(&bak_list.stdout).unwrap();
    assert!(!bak_arr.as_array().unwrap().is_empty());

    let bak_restore = run_cli(&["backup", "restore", "claude", "--json"]);
    assert!(bak_restore.status.success());

    // 6. `skill dir add` + `skill adopt --agent` (incl. lowercase `skill.md`) + `skill list` + `skill sync`
    let extra_pack = home.join("extra-skills");
    let ext_skill = extra_pack.join("lower-ext-skill");
    fs::create_dir_all(&ext_skill).unwrap();
    fs::write(
        ext_skill.join("skill.md"),
        "---\nname: lower-ext-skill\ndescription: Lowercase skill doc\n---\n# Lower\n",
    )
    .unwrap();
    let dir_add = run_cli(&[
        "skill",
        "dir",
        "add",
        extra_pack.to_str().unwrap(),
        "--recursive",
        "--json",
    ]);
    assert!(
        dir_add.status.success(),
        "{}",
        String::from_utf8_lossy(&dir_add.stderr)
    );

    let dir_list = run_cli(&["skill", "dir", "list", "--json"]);
    assert!(dir_list.status.success());

    // Adopt the ExternalDir skill with lowercase `skill.md` and enable on Claude Code
    let adopt_out = run_cli(&[
        "skill",
        "adopt",
        ext_skill.to_str().unwrap(),
        "--agent",
        "claude",
        "--json",
    ]);
    assert!(
        adopt_out.status.success(),
        "{}",
        String::from_utf8_lossy(&adopt_out.stderr)
    );
    let adopt_val: serde_json::Value = serde_json::from_slice(&adopt_out.stdout).unwrap();
    let adopted_agents = adopt_val["entry"]["agents"].as_array().unwrap();
    assert!(
        adopted_agents
            .iter()
            .any(|v| v.as_str() == Some("claude-code")),
        "adopt --agent output must reflect enabled agent immediately"
    );

    // `skill list --json` must resolve ExternalDir skills properly (`exists_on_disk: true`)
    let skill_list = run_cli(&["skill", "list", "--json"]);
    assert!(skill_list.status.success());
    let list_arr: serde_json::Value = serde_json::from_slice(&skill_list.stdout).unwrap();
    let listed_ext = list_arr
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"].as_str() == Some("lower-ext-skill"))
        .expect("lower-ext-skill in skill list");
    assert_eq!(listed_ext["exists_on_disk"].as_bool(), Some(true));

    let skill_sync = run_cli(&["skill", "sync", "--dry-run", "--json"]);
    assert!(skill_sync.status.success());

    // 7. Providers, Quota reporting, Role Routing, and Stage DAG Workflow CLI end-to-end
    // Seed fake executable shims for `omp`, `agy`, and `codex` inside `~/.local/bin`
    let local_bin = home.join(".local/bin");
    fs::create_dir_all(&local_bin).unwrap();
    let shim_ext = if cfg!(windows) { ".cmd" } else { "" };
    for cmd_name in ["omp", "agy", "codex", "claude"] {
        let shim = local_bin.join(format!("{cmd_name}{shim_ext}"));
        if cfg!(windows) {
            fs::write(&shim, "@echo off\r\necho 1.0.0\r\n").unwrap();
        } else {
            fs::write(&shim, "#!/bin/sh\necho \"1.0.0\"\n").unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    // Seed `~/.codex/config.toml` and explicit user-authored providers/routing/workflows in isolated sandbox
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "# Handwritten Codex config\nmodel = \"gpt-6.3-astra\"\n",
    )
    .unwrap();

    let mut preen_toml_raw = fs::read_to_string(cfg_dir.join("preen.toml")).unwrap_or_default();
    preen_toml_raw.push_str(
        r#"
[providers.deepseek-api]
name = "DeepSeek API"
window_kind = "payg"
window_hours = 24
bound_agents = ["omp", "open-code"]

[providers.openai-pro]
name = "ChatGPT Pro"
window_kind = "rolling"
window_hours = 5
bound_agents = ["codex", "omp"]

[providers.kimi-pro]
name = "Kimi Pro"
window_kind = "rolling"
window_hours = 5
bound_agents = ["omp"]

[models."deepseek/deepseek-chat-flash"]
provider = "deepseek-api"
roles = ["fast"]
priority = 100
preferred_agents = ["omp"]

[models."gpt-6.3-astra"]
provider = "openai-pro"
roles = ["code"]
priority = 100
preferred_agents = ["codex"]

[models."kimi-k3.1"]
provider = "kimi-pro"
roles = ["code"]
priority = 90
preferred_agents = ["omp"]

[routing]
backend = "custom-bridge"
bridge_command_template = "legacy-host --prompt {prompt_file}"

[routing.roles.fast]
description = "Fast QA"
[[routing.roles.fast.candidates]]
agent = "omp"
model = "deepseek/deepseek-chat-flash"
provider = "deepseek-api"

[routing.roles.code]
description = "Code"
[[routing.roles.code.candidates]]
agent = "codex"
model = "gpt-6.3-astra"
provider = "openai-pro"
[[routing.roles.code.candidates]]
agent = "omp"
model = "kimi-k3.1"
provider = "kimi-pro"
"#,
    );
    fs::write(cfg_dir.join("preen.toml"), preen_toml_raw).unwrap();

    fs::create_dir_all(home.join(".agents/workflows")).unwrap();
    fs::write(
        home.join(".agents/workflows/spec-driven-dev.toml"),
        r#"
id = "spec-driven-dev"
name = "Spec Driven Dev"
description = "Test workflow"

[[stages]]
id = "triage"
title = "Triage"
kind = "triage"
role = "fast"
instruction = "Triage request"

[[stages]]
id = "discuss"
title = "Discuss"
kind = "interactive"
instruction = "Discuss requirements"
outputs = [".preen/flow/{{slug}}/01-requirements.md"]
require_approval = true
"#,
    )
    .unwrap();
    fs::write(
        home.join(".agents/workflows/cross-agent-review.toml"),
        r#"
id = "cross-agent-review"
name = "Cross Agent Review"
description = "Review workflow"

[[stages]]
id = "implement"
title = "Implement"
kind = "task"
role = "code"
instruction = "Implement {{task}}"
outputs = [".preen/flow/{{slug}}/patch-notes.md"]
check_command = "exit 1"
worktree_isolation = true
"#,
    )
    .unwrap();

    let sync_skill = run_cli(&["route", "sync-skill", "--json"]);
    assert!(
        sync_skill.status.success(),
        "{}",
        String::from_utf8_lossy(&sync_skill.stderr)
    );
    assert!(
        home.join(".agents/skills/preen-routing-policy/SKILL.md")
            .is_file()
    );

    // Deterministic role routing: `fast -> omp`, `design -> antigravity`, `code -> codex (gpt-6.3-astra)`
    let pick_fast = run_cli(&["route", "pick", "--role", "fast", "--json"]);
    assert!(pick_fast.status.success());
    let fast_json: serde_json::Value = serde_json::from_slice(&pick_fast.stdout).unwrap();
    assert_eq!(fast_json["agent"].as_str(), Some("omp"));

    let pick_code = run_cli(&["route", "pick", "--role", "code", "--json"]);
    assert!(pick_code.status.success());
    let code_json: serde_json::Value = serde_json::from_slice(&pick_code.stdout).unwrap();
    assert_eq!(code_json["agent"].as_str(), Some("codex"));
    assert_eq!(code_json["model"].as_str(), Some("gpt-6.3-astra"));

    // Report 429 cooldown on `gpt-6.3-astra` -> `code` deterministically falls back to `omp` (`kimi-k3.1`)!
    let cd_out = run_cli(&[
        "quota",
        "cooldown",
        "--model",
        "gpt-6.3-astra",
        "--for",
        "30m",
        "--reason",
        "429",
        "--json",
    ]);
    assert!(cd_out.status.success());

    let pick_code_fb = run_cli(&["route", "pick", "--role", "code", "--json"]);
    assert!(pick_code_fb.status.success());
    let code_fb_json: serde_json::Value = serde_json::from_slice(&pick_code_fb.stdout).unwrap();
    assert_eq!(code_fb_json["agent"].as_str(), Some("omp"));
    assert_eq!(code_fb_json["model"].as_str(), Some("kimi-k3.1"));
    assert_eq!(code_fb_json["fallback_used"].as_bool(), Some(true));

    // Clear cooldown -> restores `codex` as `code` winner
    let clear_out = run_cli(&["quota", "clear", "gpt-6.3-astra", "--json"]);
    assert!(clear_out.status.success());

    // Compile workflow triggers across Claude, Gemini CLI, Windsurf, OMP, and Pi
    let flow_en = run_cli(&[
        "flow",
        "enable",
        "spec-driven-dev",
        "--agent",
        "claude,gemini,windsurf,omp,pi",
        "--json",
    ]);
    assert!(
        flow_en.status.success(),
        "{}",
        String::from_utf8_lossy(&flow_en.stderr)
    );
    assert!(
        home.join(".gemini/commands/flow-spec-driven-dev.toml")
            .is_file()
    );
    assert!(
        home.join(".codeium/windsurf/global_workflows/flow-spec-driven-dev.md")
            .is_file()
    );
    assert!(
        home.join(".omp/agent/prompts/flow-spec-driven-dev.md")
            .is_file()
    );
    assert!(
        home.join(".pi/agent/prompts/flow-spec-driven-dev.md")
            .is_file()
    );

    // Run deterministic stage state machine inside a test project workspace
    let proj = tmp.path().join("sample-proj");
    fs::create_dir_all(&proj).unwrap();
    let start_out = run_cli(&[
        "flow",
        "start",
        "spec-driven-dev",
        "--slug",
        "export-csv",
        "--task",
        "Add CSV export endpoint",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(start_out.status.success());
    let s0: serde_json::Value = serde_json::from_slice(&start_out.stdout).unwrap();
    assert_eq!(s0["stage_id"].as_str(), Some("triage"));

    // Advance triage -> discuss
    let next1 = run_cli(&[
        "flow",
        "next",
        "export-csv",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let s1: serde_json::Value = serde_json::from_slice(&next1.stdout).unwrap();
    assert_eq!(s1["stage_id"].as_str(), Some("discuss"));

    // Attempting to advance `discuss` without writing `01-requirements.md` blocks at gate!
    let blocked = run_cli(&[
        "flow",
        "next",
        "export-csv",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let sb: serde_json::Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(sb["status"].as_str(), Some("blocked_gate"));
    fs::write(
        proj.join(".preen/flow/export-csv/01-requirements.md"),
        "# Requirements\n",
    )
    .unwrap();
    let done_discuss = run_cli(&[
        "flow",
        "next",
        "export-csv",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        done_discuss.status.success(),
        "{}",
        String::from_utf8_lossy(&done_discuss.stderr)
    );
    let done_discuss_json: serde_json::Value =
        serde_json::from_slice(&done_discuss.stdout).unwrap();
    assert_eq!(done_discuss_json["status"].as_str(), Some("completed"));

    // Sidecar lifecycle: Preen writes a prompt; the external host writes outputs in its own worktree.
    let external_worktree = tmp.path().join("external-worktree");
    fs::create_dir_all(&external_worktree).unwrap();
    let rev_start = run_cli(&[
        "flow",
        "start",
        "cross-agent-review",
        "--slug",
        "codex-run",
        "--task",
        "Verify sidecar dispatch",
        "--cwd",
        proj.to_str().unwrap(),
        "--artifact-dir",
        external_worktree.to_str().unwrap(),
        "--json",
    ]);
    assert!(rev_start.status.success());
    let dispatch: serde_json::Value = serde_json::from_slice(&rev_start.stdout).unwrap();
    assert_eq!(
        dispatch["execution_mode"].as_str(),
        Some("external-dispatch")
    );
    let prompt_file = dispatch["prompt_file"].as_str().expect("prompt_file");
    assert!(PathBuf::from(prompt_file).is_file());
    assert!(proj.join(".preen/flow/codex-run/state.json").is_file());
    assert!(proj.join(".preen/flow/codex-run/.state.lock").is_file());
    assert!(
        !external_worktree
            .join(".preen/flow/codex-run/state.json")
            .exists()
    );

    let prompt_out = run_cli(&[
        "flow",
        "prompt",
        "codex-run",
        "--cwd",
        proj.to_str().unwrap(),
        "--artifact-dir",
        external_worktree.to_str().unwrap(),
        "--json",
    ]);
    assert!(prompt_out.status.success());
    fs::create_dir_all(external_worktree.join(".preen/flow/codex-run")).unwrap();
    fs::write(
        external_worktree.join(".preen/flow/codex-run/patch-notes.md"),
        "External host completed the stage\n",
    )
    .unwrap();
    let next_external = run_cli(&[
        "flow",
        "next",
        "codex-run",
        "--cwd",
        proj.to_str().unwrap(),
        "--artifact-dir",
        external_worktree.to_str().unwrap(),
        "--skip-checks",
        "--json",
    ]);
    assert!(next_external.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&next_external.stdout).unwrap()["status"]
            .as_str(),
        Some("completed")
    );

    for compiled in [
        home.join(".gemini/commands/flow-spec-driven-dev.toml"),
        home.join(".codeium/windsurf/global_workflows/flow-spec-driven-dev.md"),
        home.join(".omp/agent/prompts/flow-spec-driven-dev.md"),
        home.join(".pi/agent/prompts/flow-spec-driven-dev.md"),
        home.join(".claude/skills/flow-spec-driven-dev/SKILL.md"),
    ] {
        let body = fs::read_to_string(&compiled).unwrap();
        assert!(
            !body.contains("step-run"),
            "runner leaked into {compiled:?}"
        );
        assert!(body.contains("external-dispatch"));
        if compiled.to_string_lossy().contains("windsurf") {
            assert!(body.len() <= 12_000);
        }
    }

    // Verify AI-native structured data commands:
    // 1. `preen skill new --body ... --agent universal,codex --json` + `preen skill show --json`
    let skill_new = run_cli(&[
        "skill",
        "new",
        "ai-data-skill",
        "--description",
        "Created directly via structured CLI data",
        "--tags",
        "ai,data",
        "--body",
        "# AI Data Skill\nExecute deterministic steps.",
        "--agent",
        "universal,codex",
        "--json",
    ]);
    assert!(
        skill_new.status.success(),
        "{}",
        String::from_utf8_lossy(&skill_new.stderr)
    );
    let skill_show = run_cli(&["skill", "show", "ai-data-skill", "--json"]);
    assert!(skill_show.status.success());
    let skill_show_json: serde_json::Value = serde_json::from_slice(&skill_show.stdout).unwrap();
    assert_eq!(skill_show_json["id"].as_str(), Some("ai-data-skill"));
    assert_eq!(skill_show_json["universal"].as_bool(), Some(true));
    assert!(
        skill_show_json["markdown_body"]
            .as_str()
            .unwrap_or("")
            .contains("Execute deterministic steps.")
    );

    // 2. `preen mcp show --json` masks raw secret tokens while keeping env placeholders readable
    let mcp_secret_add = run_cli(&[
        "mcp",
        "add",
        "secret-check-mcp",
        "--transport",
        "http",
        "--url",
        "https://example.com/mcp",
        "--header",
        "Authorization=Bearer sk-super-secret-raw-token-123456",
        "--header",
        "X-Env-Ref=${env:PUBLIC_REF_VAR}",
        "--json",
    ]);
    assert!(mcp_secret_add.status.success());
    let mcp_show = run_cli(&["mcp", "show", "secret-check-mcp", "--json"]);
    assert!(mcp_show.status.success());
    let mcp_show_json: serde_json::Value = serde_json::from_slice(&mcp_show.stdout).unwrap();
    let auth_masked = mcp_show_json["headers"]["Authorization"]
        .as_str()
        .unwrap_or("");
    assert!(
        !auth_masked.contains("sk-super-secret-raw-token-123456"),
        "raw secret token must be masked by default: {auth_masked}"
    );
    assert_eq!(
        mcp_show_json["headers"]["X-Env-Ref"].as_str(),
        Some("${env:PUBLIC_REF_VAR}")
    );

    // 3. `preen flow set --data <json> --agent gemini --json` + `preen flow show --json`
    let flow_payload = serde_json::json!({
        "id": "ai-direct-flow",
        "name": "AI Direct Flow",
        "description": "Created directly from structured JSON without temp files",
        "tags": ["json", "sop"],
        "stages": [
            {
                "id": "plan",
                "title": "Plan",
                "kind": "task",
                "role": "design",
                "instruction": "Write plan for {{task}}",
                "outputs": [".preen/flow/{{slug}}/plan.md"]
            },
            {
                "id": "build",
                "title": "Build",
                "kind": "task",
                "role": "code",
                "instruction": "Implement plan",
                "inputs": [".preen/flow/{{slug}}/plan.md"]
            }
        ]
    })
    .to_string();
    let flow_set = run_cli(&[
        "flow",
        "set",
        "--data",
        &flow_payload,
        "--agent",
        "gemini",
        "--json",
    ]);
    assert!(
        flow_set.status.success(),
        "{}",
        String::from_utf8_lossy(&flow_set.stderr)
    );
    assert!(
        home.join(".gemini/commands/flow-ai-direct-flow.toml")
            .is_file()
    );
    let flow_show = run_cli(&["flow", "show", "ai-direct-flow", "--json"]);
    assert!(flow_show.status.success());
    let flow_show_json: serde_json::Value = serde_json::from_slice(&flow_show.stdout).unwrap();
    assert_eq!(flow_show_json["id"].as_str(), Some("ai-direct-flow"));
    assert_eq!(flow_show_json["stages"].as_array().map(Vec::len), Some(2));
}

#[test]
fn regression_security_readonly_sandbox_symlink_escape_adapters_and_parked_skills() {
    let bin = env!("CARGO_BIN_EXE_preen");

    // 1. Read-only filesystem test (Unix `0o555`) + `--json` structured error contract
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro_tmp = tempfile::tempdir().expect("ro tempdir");
        let ro_home = ro_tmp.path().join("home");
        fs::create_dir_all(&ro_home).unwrap();
        let ro_parent = ro_tmp.path().join("readonly_parent");
        fs::create_dir_all(&ro_parent).unwrap();
        fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o555)).unwrap();

        let ro_cfg = ro_parent.join("preen_cfg");
        let ro_data = ro_parent.join("preen_data");
        let scan_ro = Command::new(bin)
            .args(["scan", "--json"])
            .env("PREEN_HOME_DIR", &ro_home)
            .env("PREEN_CONFIG_DIR", &ro_cfg)
            .env("PREEN_DATA_DIR", &ro_data)
            .output()
            .expect("run scan in ro sandbox");
        let route_ro = Command::new(bin)
            .args(["route", "list", "--json"])
            .env("PREEN_HOME_DIR", &ro_home)
            .env("PREEN_CONFIG_DIR", &ro_cfg)
            .env("PREEN_DATA_DIR", &ro_data)
            .output()
            .expect("run route list in ro sandbox");
        let err_json_out = Command::new(bin)
            .args(["flow", "show", "nonexistent-flow", "--json"])
            .env("PREEN_HOME_DIR", &ro_home)
            .env("PREEN_CONFIG_DIR", &ro_cfg)
            .env("PREEN_DATA_DIR", &ro_data)
            .output()
            .expect("run failing json cmd");

        // Restore permissions so TempDir cleanup succeeds
        fs::set_permissions(&ro_parent, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            scan_ro.status.success(),
            "read-only `scan --json` failed on read-only FS: {}",
            String::from_utf8_lossy(&scan_ro.stderr)
        );
        assert!(
            route_ro.status.success(),
            "read-only `route list --json` failed on read-only FS: {}",
            String::from_utf8_lossy(&route_ro.stderr)
        );
        assert!(!err_json_out.status.success());
        let err_payload: serde_json::Value =
            serde_json::from_slice(&err_json_out.stdout).expect("structured JSON error on stdout");
        assert_eq!(err_payload["ok"].as_bool(), Some(false));
        assert!(err_payload["error"].as_str().is_some_and(|s| !s.is_empty()));
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = PreenPaths::for_root(tmp.path());
    let home = paths.home_dir.clone();
    let cfg_dir = paths.config_dir.clone();
    let data_dir = paths.data_dir.clone();
    fs::create_dir_all(&home).unwrap();
    let run_cli = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PREEN_HOME_DIR", &home)
            .env("PREEN_CONFIG_DIR", &cfg_dir)
            .env("PREEN_DATA_DIR", &data_dir)
            .output()
            .expect("run preen cli")
    };

    // 2. Symlink escape rejection during local skill import
    #[cfg(unix)]
    {
        let outside_secret = tmp.path().join("outside-secret.txt");
        fs::write(&outside_secret, "TOP_SECRET_HOST_DATA").unwrap();
        let malicious_skill = tmp.path().join("evil-skill");
        fs::create_dir_all(&malicious_skill).unwrap();
        fs::write(
            malicious_skill.join("SKILL.md"),
            "---\nname: evil-skill\ndescription: attempts symlink escape\n---\n# Evil\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&outside_secret, malicious_skill.join("leaked.txt")).unwrap();

        let imp_evil = run_cli(&[
            "skill",
            "import",
            malicious_skill.to_str().unwrap(),
            "--json",
        ]);
        assert!(
            !imp_evil.status.success(),
            "symlink escaping skill directory must be rejected"
        );
        assert!(
            !paths
                .skills_store_dir()
                .join("evil-skill")
                .join("leaked.txt")
                .exists()
        );
    }

    // 3. OMP uppercase literal preservation & `disabledServers`, plus Codex `env_vars` & inline comments
    let omp_cfg = adapter_for(AgentId::Omp).config_path(&paths);
    fs::create_dir_all(omp_cfg.parent().unwrap()).unwrap();
    fs::write(
        &omp_cfg,
        r#"{
  "disabledServers": ["muted-omp", "active-omp"],
  "mcpServers": {
    "omp-lit": {
      "command": "node",
      "args": ["STDIO"],
      "env": {
        "LOG_LEVEL": "INFO",
        "OMP_API_KEY": "OMP_REAL_SECRET_VAR"
      }
    },
    "muted-omp": {
      "command": "npx",
      "args": ["-y", "muted-pkg"]
    }
  }
}"#,
    )
    .unwrap();
    let omp_read = adapter_for(AgentId::Omp).read_mcp_servers(&paths).unwrap();
    assert!(
        !omp_read.contains_key("muted-omp"),
        "OMP disabledServers entry must not be read as active"
    );
    let omp_lit = &omp_read["omp-lit"];
    assert_eq!(omp_lit.args, vec!["STDIO".to_string()]);
    assert_eq!(
        omp_lit.env.get("LOG_LEVEL").map(String::as_str),
        Some("INFO"),
        "ordinary uppercase enum literals like INFO must not be corrupted into ${{env:INFO}}"
    );
    assert_eq!(
        omp_lit.env.get("OMP_API_KEY").map(String::as_str),
        Some("${env:OMP_REAL_SECRET_VAR}")
    );
    // Writing `active-omp` as enabled removes it from `disabledServers` while keeping `muted-omp`
    adapter_for(AgentId::Omp)
        .upsert_or_remove_mcp(&paths, "active-omp", Some(omp_lit), 3)
        .unwrap();
    let omp_raw_after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&omp_cfg).unwrap()).unwrap();
    let disabled_after: Vec<&str> = omp_raw_after["disabledServers"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(disabled_after, vec!["muted-omp"]);

    let codex_cfg = adapter_for(AgentId::Codex).config_path(&paths);
    fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
    fs::write(
        &codex_cfg,
        r#"# Top-level Codex comment
model = "gpt-5.4" # inline model comment

[mcp_servers.codex-fwd]
command = "npx" # keep command comment
args = ["-y", "demo-mcp"]
env_vars = ["OPENAI_API_KEY", "CUSTOM_TOKEN"]

[mcp_servers.codex-fwd.env]
STATIC_MODE = "FAST"
"#,
    )
    .unwrap();
    let codex_read = adapter_for(AgentId::Codex)
        .read_mcp_servers(&paths)
        .unwrap();
    let fwd = &codex_read["codex-fwd"];
    assert_eq!(
        fwd.env.get("OPENAI_API_KEY").map(String::as_str),
        Some("${env:OPENAI_API_KEY}")
    );
    assert_eq!(fwd.env.get("STATIC_MODE").map(String::as_str), Some("FAST"));
    adapter_for(AgentId::Codex)
        .upsert_or_remove_mcp(&paths, "codex-fwd", Some(fwd), 3)
        .unwrap();
    let codex_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_after.contains("# inline model comment"));
    assert!(codex_after.contains("env_vars = ["));
    assert!(codex_after.contains("\"OPENAI_API_KEY\""));

    // 4. `mcp list --json` masks raw secrets by default and `--reveal` shows them
    let add_sec = run_cli(&[
        "mcp",
        "add",
        "list-mask-srv",
        "--transport",
        "http",
        "--url",
        "https://api.example.com/mcp",
        "--header",
        "Authorization=Bearer sk-live-raw-secret-99887766",
        "--json",
    ]);
    assert!(add_sec.status.success());
    let list_masked = run_cli(&["mcp", "list", "--json"]);
    assert!(list_masked.status.success());
    let masked_str = String::from_utf8_lossy(&list_masked.stdout);
    assert!(
        !masked_str.contains("sk-live-raw-secret-99887766"),
        "`mcp list --json` leaked raw secret: {masked_str}"
    );
    let list_revealed = run_cli(&["mcp", "list", "--reveal", "--json"]);
    assert!(list_revealed.status.success());
    assert!(String::from_utf8_lossy(&list_revealed.stdout).contains("sk-live-raw-secret-99887766"));

    // 5. `skill install-self` progressive disclosure references + physical park/unpark of universal store skills
    fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
    let self_inst = run_cli(&["skill", "install-self", "--json"]);
    assert!(self_inst.status.success());
    for ref_name in [
        "workflows-dag.md",
        "routing-and-quota.md",
        "agent-lifecycle.md",
    ] {
        assert!(
            paths
                .skills_store_dir()
                .join("preen/references")
                .join(ref_name)
                .is_file(),
            "missing progressive disclosure reference `{ref_name}`"
        );
    }

    let new_park = run_cli(&[
        "skill",
        "new",
        "parkable-skill",
        "--description",
        "Test universal parking",
        "--body",
        "# Parkable",
        "--agent",
        "universal,codex",
        "--json",
    ]);
    assert!(new_park.status.success());
    assert!(
        paths
            .skills_store_dir()
            .join("parkable-skill/SKILL.md")
            .is_file()
    );

    let dis_univ = run_cli(&[
        "skill",
        "disable",
        "parkable-skill",
        "--agent",
        "universal",
        "--json",
    ]);
    assert!(dis_univ.status.success());
    assert!(
        !paths.skills_store_dir().join("parkable-skill").exists(),
        "disabling universal must relocate store-backed skill out of ~/.agents/skills"
    );
    assert!(
        paths
            .parked_skills_store_dir()
            .join("parkable-skill/SKILL.md")
            .is_file(),
        "parked skill must reside in parked-skills store"
    );
    assert!(
        home.join(".codex/skills/parkable-skill/SKILL.md").is_file(),
        "explicit codex mount must remain intact after universal parking"
    );

    let re_univ = run_cli(&[
        "skill",
        "enable",
        "parkable-skill",
        "--agent",
        "universal",
        "--json",
    ]);
    assert!(re_univ.status.success());
    assert!(
        paths
            .skills_store_dir()
            .join("parkable-skill/SKILL.md")
            .is_file()
    );
    assert!(
        !paths
            .parked_skills_store_dir()
            .join("parkable-skill")
            .exists()
    );

    // 6. Workflow `flow-*` triggers must NEVER be self-cannibalized into `[skills]` by `auto`,
    //    and `auto --on-conflict rename` must be idempotent across repeated runs!
    let wf_json = serde_json::json!({
        "id": "anti-cannibal",
        "name": "Anti Cannibal Flow",
        "description": "Ensure compiled flow-* skills are never auto-imported as unmanaged skills",
        "stages": [{
            "id": "only",
            "title": "Only",
            "kind": "task",
            "instruction": "Write .preen/flow/{{slug}}/out.md",
            "outputs": [".preen/flow/{{slug}}/out.md"]
        }]
    })
    .to_string();
    let wf_set = run_cli(&[
        "flow",
        "set",
        "--data",
        &wf_json,
        "--agent",
        "codex,antigravity",
        "--json",
    ]);
    assert!(wf_set.status.success());

    // Seed a conflicting MCP server in OMP with the same key `list-mask-srv` but different URL
    fs::write(
        &omp_cfg,
        r#"{
  "mcpServers": {
    "list-mask-srv": {
      "type": "http",
      "url": "https://different.example.com/mcp"
    }
  }
}"#,
    )
    .unwrap();
    let auto1 = run_cli(&["auto", "--on-conflict", "rename", "--json"]);
    assert!(auto1.status.success());
    let auto2 = run_cli(&["auto", "--on-conflict", "rename", "--json"]);
    assert!(auto2.status.success());

    let cfg_loaded = PreenConfig::load_or_default(&paths).unwrap();
    assert!(
        !cfg_loaded.skills.contains_key("flow-anti-cannibal"),
        "compiled workflow trigger `flow-anti-cannibal` was falsely cannibalized into `[skills]`!"
    );
    assert!(
        cfg_loaded.mcp_servers.contains_key("list-mask-srv-omp"),
        "expected single suffixed `list-mask-srv-omp`"
    );
    assert!(
        !cfg_loaded
            .mcp_servers
            .keys()
            .any(|k| k.contains("-omp-omp")),
        "RenameWithSuffix was not idempotent on second run: {:?}",
        cfg_loaded.mcp_servers.keys().collect::<Vec<_>>()
    );
}

#[test]
fn regression_superpowers_lite_v2_conditional_dag_sha256_lock_and_attempt_archiving() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = PreenPaths::for_root(tmp.path());
    let home = paths.home_dir.clone();
    let cfg_dir = paths.config_dir.clone();
    let data_dir = paths.data_dir.clone();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".omp/agent")).unwrap();
    fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
    let bin = env!("CARGO_BIN_EXE_preen");
    let run_cli = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PREEN_HOME_DIR", &home)
            .env("PREEN_CONFIG_DIR", &cfg_dir)
            .env("PREEN_DATA_DIR", &data_dir)
            .output()
            .expect("run preen cli")
    };

    let superpowers_v2 = serde_json::json!({
        "id": "superpowers-lite",
        "name": "Superpowers Lite 工程交付流",
        "description": "分级自适应 Superpowers 研发工作流",
        "tags": ["superpowers", "tdd", "adaptive-dag"],
        "stages": [
            {
                "id": "triage",
                "title": "复杂度分流与基线测试探针",
                "kind": "triage",
                "role": "fast",
                "instruction": "勘察任务 {{task}}",
                "outputs": [".preen/flow/{{slug}}/00-triage.md", ".preen/flow/{{slug}}/verify.sh"]
            },
            {
                "id": "brainstorm",
                "title": "需求澄清与分级设计对齐",
                "kind": "interactive",
                "instruction": "对齐设计 {{task}}",
                "inputs": [".preen/flow/{{slug}}/00-triage.md"],
                "outputs": [".preen/flow/{{slug}}/01-design.md"],
                "require_approval": true,
                "transitions": [{
                    "match_file": ".preen/flow/{{slug}}/00-triage.md",
                    "match_pattern": "^COMPLEXITY:\\s*S$",
                    "goto": "implement"
                }]
            },
            {
                "id": "plan",
                "title": "原子任务拆解与门禁脚本锁定",
                "kind": "task",
                "role": "design",
                "instruction": "拆解计划",
                "inputs": [".preen/flow/{{slug}}/01-design.md"],
                "outputs": [".preen/flow/{{slug}}/02-plan.md", ".preen/flow/{{slug}}/verify.sh"]
            },
            {
                "id": "implement",
                "title": "TDD 实现与根因排错",
                "kind": "task",
                "role": "code",
                "instruction": "TDD 实现",
                "inputs": [".preen/flow/{{slug}}/01-design.md"],
                "outputs": [".preen/flow/{{slug}}/03-impl.md"]
            },
            {
                "id": "verify",
                "title": "两段式独立审查与实证测试门禁",
                "kind": "verify",
                "role": "review",
                "instruction": "独立审查",
                "inputs": [".preen/flow/{{slug}}/01-design.md", ".preen/flow/{{slug}}/03-impl.md"],
                "outputs": [".preen/flow/{{slug}}/04-verify.md"],
                "check_command": "(grep -Eq '^VERDICT:[[:space:]]*PASS[[:space:]]*$' .preen/flow/{{slug}}/04-verify.md || exit 1) && sh -eu .preen/flow/{{slug}}/verify.sh",
                "on_fail_goto": "implement",
                "max_retries": 3
            },
            {
                "id": "finish",
                "title": "交互式收尾核验与交付归档",
                "kind": "interactive",
                "instruction": "收尾交付",
                "inputs": [".preen/flow/{{slug}}/01-design.md", ".preen/flow/{{slug}}/04-verify.md"],
                "outputs": [".preen/flow/{{slug}}/05-delivery.md"]
            }
        ]
    })
    .to_string();

    let set_out = run_cli(&[
        "flow",
        "set",
        "--data",
        &superpowers_v2,
        "--agent",
        "codex,omp,antigravity",
        "--json",
    ]);
    assert!(
        set_out.status.success(),
        "{}",
        String::from_utf8_lossy(&set_out.stderr)
    );
    let agy_md =
        fs::read_to_string(home.join(".gemini/antigravity/skills/flow-superpowers-lite/SKILL.md"))
            .unwrap();
    let codex_md =
        fs::read_to_string(home.join(".codex/skills/flow-superpowers-lite/SKILL.md")).unwrap();
    assert!(!agy_md.contains("disable-model-invocation: true"));
    assert!(codex_md.contains("disable-model-invocation: true"));
    for body in [&agy_md, &codex_md] {
        assert!(!body.contains("step-run"));
        assert!(body.contains("external-dispatch"));
        assert!(body.contains("quota cooldown"));
        assert!(!body.contains("flow approve"));
        assert!(!body.contains("awaiting_approval"));
        assert!(!body.contains("human-approval-required"));
    }

    let flow_show = run_cli(&["flow", "show", "superpowers-lite", "--json"]);
    assert!(flow_show.status.success());
    let flow_show_json: serde_json::Value = serde_json::from_slice(&flow_show.stdout).unwrap();
    for stage in flow_show_json["stages"].as_array().unwrap() {
        assert!(stage.get("require_approval").is_none());
    }

    let proj = tmp.path().join("demo-repo");
    fs::create_dir_all(&proj).unwrap();

    // --- Case A: `COMPLEXITY: S` skips `plan`, enforces SHA-256 contract lock & `.attempt-1` archiving ---
    let start_s = run_cli(&[
        "flow",
        "start",
        "superpowers-lite",
        "--slug",
        "fix-typo",
        "--task",
        "Fix button label typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(start_s.status.success());
    let s_dir = proj.join(".preen/flow/fix-typo");
    let start_s_json: serde_json::Value = serde_json::from_slice(&start_s.stdout).unwrap();
    assert!(
        start_s_json["prompt_file"]
            .as_str()
            .is_some_and(|p| PathBuf::from(p).is_file())
    );
    let active_flows_path = data_dir.join("active_flows.json");
    assert!(!active_flows_path.exists());
    let active_flows_sentinel: &[u8] = b"{corrupted-active-flows-sentinel";
    fs::write(&active_flows_path, active_flows_sentinel).unwrap();
    fs::write(
        s_dir.join("00-triage.md"),
        "COMPLEXITY: S\nBASELINE_TEST: PASS\n",
    )
    .unwrap();
    fs::write(
        s_dir.join("verify.sh"),
        "#!/bin/sh\nset -eu\ntest -f app_fixed.txt\n",
    )
    .unwrap();

    // Advance triage -> brainstorm
    let to_bs = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let bs_json: serde_json::Value = serde_json::from_slice(&to_bs.stdout).unwrap();
    assert_eq!(bs_json["stage_id"].as_str(), Some("brainstorm"));

    // `flow --help` no longer lists `approve`; legacy `flow approve` is rejected by clap.
    let flow_help = run_cli(&["flow", "--help"]);
    assert!(flow_help.status.success());
    let flow_help_text = String::from_utf8_lossy(&flow_help.stdout);
    assert!(!flow_help_text.contains("approve"), "{flow_help_text}");

    let legacy_approve = run_cli(&[
        "flow",
        "approve",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(!legacy_approve.status.success());
    let approve_stderr = String::from_utf8_lossy(&legacy_approve.stderr);
    assert!(
        approve_stderr.contains("unrecognized subcommand") && approve_stderr.contains("approve"),
        "{approve_stderr}"
    );

    // Missing `01-design.md` still blocks; once written, a single `next` advances via S transition.
    let missing_design = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&missing_design.stdout).unwrap()["status"]
            .as_str(),
        Some("blocked_gate")
    );
    fs::write(s_dir.join("01-design.md"), "# Micro-spec\nFix label.\n").unwrap();
    let status_query = run_cli(&[
        "flow",
        "status",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(status_query.status.success());
    assert_eq!(fs::read(&active_flows_path).unwrap(), active_flows_sentinel);
    let to_impl = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let impl_json: serde_json::Value = serde_json::from_slice(&to_impl.stdout).unwrap();
    assert_eq!(
        impl_json["stage_id"].as_str(),
        Some("implement"),
        "COMPLEXITY: S must fast-track directly from brainstorm to implement, skipping plan!"
    );

    // 3) Tamper with locked `verify.sh` during `implement` -> Gate 0 blocks for SHA-256 contract violation!
    fs::write(s_dir.join("03-impl.md"), "- [x] Updated label\n").unwrap();
    fs::write(s_dir.join("verify.sh"), "#!/bin/sh\nexit 0\n").unwrap();
    let tampered = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let tampered_json: serde_json::Value = serde_json::from_slice(&tampered.stdout).unwrap();
    assert_eq!(tampered_json["status"].as_str(), Some("blocked_gate"));
    assert!(
        tampered_json["blocker"]
            .as_str()
            .unwrap_or("")
            .contains("安全门禁拦截"),
        "expected SHA-256 tamper block, got: {tampered_json}"
    );

    // Restore authentic `verify.sh` -> advances to `verify`
    fs::write(
        s_dir.join("verify.sh"),
        "#!/bin/sh\nset -eu\ntest -f app_fixed.txt\n",
    )
    .unwrap();
    let to_ver = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let ver_json: serde_json::Value = serde_json::from_slice(&to_ver.stdout).unwrap();
    assert_eq!(ver_json["stage_id"].as_str(), Some("verify"));

    // 4) Fail `verify` (`app_fixed.txt` missing) -> rolls back to `implement` AND archives `.attempt-1`!
    fs::write(
        s_dir.join("04-verify.md"),
        "Review round 1\nVERDICT: PASS\n",
    )
    .unwrap();
    let rb = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let rb_json: serde_json::Value = serde_json::from_slice(&rb.stdout).unwrap();
    assert_eq!(rb_json["stage_id"].as_str(), Some("implement"));
    assert!(!s_dir.join("03-impl.md").exists());
    assert!(!s_dir.join("04-verify.md").exists());
    assert!(s_dir.join("03-impl.md.attempt-1").is_file());
    assert!(s_dir.join("04-verify.md.attempt-1").is_file());
    assert!(s_dir.join("prompt-implement.md.attempt-1").is_file());
    assert_eq!(fs::read(&active_flows_path).unwrap(), active_flows_sentinel);

    // Round 2: create `app_fixed.txt`, write fresh `03-impl.md` & `04-verify.md` -> passes `verify` -> `finish` -> `completed`!
    fs::write(proj.join("app_fixed.txt"), "fixed\n").unwrap();
    fs::write(s_dir.join("03-impl.md"), "- [x] Fixed app_fixed.txt\n").unwrap();
    let to_ver2 = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&to_ver2.stdout).unwrap()["stage_id"].as_str(),
        Some("verify")
    );
    fs::write(
        s_dir.join("04-verify.md"),
        "Empirical run exit 0\nVERDICT: PASS\n",
    )
    .unwrap();
    let to_fin = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let fin_json: serde_json::Value = serde_json::from_slice(&to_fin.stdout).unwrap();
    assert_eq!(fin_json["stage_id"].as_str(), Some("finish"));
    assert_eq!(fin_json["stage_kind"].as_str(), Some("interactive"));

    fs::write(s_dir.join("05-delivery.md"), "# Delivered\n").unwrap();
    let done_s = run_cli(&[
        "flow",
        "next",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let done_json: serde_json::Value = serde_json::from_slice(&done_s.stdout).unwrap();
    assert_eq!(done_json["status"].as_str(), Some("completed"));
    assert_eq!(fs::read(&active_flows_path).unwrap(), active_flows_sentinel);

    // --- Case B: `COMPLEXITY: M` enters `plan` and re-locks refined `verify.sh` ---
    let start_m = run_cli(&[
        "flow",
        "start",
        "superpowers-lite",
        "--slug",
        "multi-mod",
        "--task",
        "Add multi-module cache",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(start_m.status.success());
    let m_dir = proj.join(".preen/flow/multi-mod");
    fs::write(
        m_dir.join("00-triage.md"),
        "COMPLEXITY: M\nBASELINE_TEST: PASS\n",
    )
    .unwrap();
    fs::write(m_dir.join("verify.sh"), "#!/bin/sh\nset -eu\ntrue\n").unwrap();
    let _ = run_cli(&[
        "flow",
        "next",
        "multi-mod",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    fs::write(m_dir.join("01-design.md"), "# Design M\n").unwrap();
    let to_plan = run_cli(&[
        "flow",
        "next",
        "multi-mod",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let plan_json: serde_json::Value = serde_json::from_slice(&to_plan.stdout).unwrap();
    assert_eq!(
        plan_json["stage_id"].as_str(),
        Some("plan"),
        "COMPLEXITY: M must proceed to plan stage!"
    );
    // `plan` refines `verify.sh` and outputs `02-plan.md` -> new `verify.sh` hash is locked for downstream stages
    fs::write(m_dir.join("02-plan.md"), "- [ ] Task 1: cache module\n").unwrap();
    fs::write(
        m_dir.join("verify.sh"),
        "#!/bin/sh\nset -eu\ntest -f app_fixed.txt\n",
    )
    .unwrap();
    let m_to_impl = run_cli(&[
        "flow",
        "next",
        "multi-mod",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    let m_impl_json: serde_json::Value = serde_json::from_slice(&m_to_impl.stdout).unwrap();
    assert_eq!(m_impl_json["stage_id"].as_str(), Some("implement"));
}

// ---------------------------------------------------------------------------
// flow task 端到端测试
// ---------------------------------------------------------------------------

fn task_test_cli(proj: &Path, args: &[&str]) -> std::process::Output {
    let tag = proj.file_name().and_then(|s| s.to_str()).unwrap_or("ws");
    let base = proj
        .parent()
        .unwrap_or(proj)
        .join(format!(".cli-env-{tag}"));
    let home = base.join("home");
    let cfg = base.join("cfg");
    let data = base.join("data");
    for d in [&home, &cfg, &data] {
        fs::create_dir_all(d).unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_preen"))
        .args(args)
        .env("PREEN_HOME_DIR", &home)
        .env("PREEN_CONFIG_DIR", &cfg)
        .env("PREEN_DATA_DIR", &data)
        .output()
        .expect("run preen cli")
}

fn task_ok_json(proj: &Path, args: &[&str]) -> (serde_json::Value, String) {
    let out = task_test_cli(proj, args);
    assert!(
        out.status.success(),
        "command {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8(out.stdout).unwrap();
    assert!(!raw.contains("approved"), "forbidden key in {raw}");
    assert!(!raw.contains("can_proceed"), "forbidden key in {raw}");
    let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(val["schema_version"], "advisory-v1");
    assert!(val.get("data").is_some());
    assert!(val.get("completeness").is_some());
    assert!(val.get("diagnostics").is_some());
    (val, raw)
}

fn diag_codes(val: &serde_json::Value) -> Vec<String> {
    val["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["code"].as_str().map(str::to_string))
        .collect()
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(cur).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.path());
        for e in entries {
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap().to_path_buf();
            if p.is_dir() {
                out.insert(rel.clone(), b"<dir>".to_vec());
                walk(base, &p, out);
            } else {
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    if root.exists() {
        walk(root, root, &mut out);
    }
    out
}

#[test]
fn flow_task_plan_compat_conflicts_cycles_and_save_without_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let plan = serde_json::json!([
        {"id":"A","role":"backend","write":["src/a.rs"],"prompt":"SECRET_PROMPT_A"},
        {"id":"B","role":"backend","write":["src/a.rs"],"prompt":"SECRET_PROMPT_B"},
        {"id":"C","role":"backend","read":["src/shared.rs"],"batch":0},
        {"id":"D","role":"backend","read":["src/shared.rs"],"batch":0},
        {"id":"G","role":"backend","prompt":"missing scope"},
        {"id":"C1","role":"backend","deps":["C2"],"write":["src/c1"]},
        {"id":"C2","role":"backend","deps":["C1"],"write":["src/c2"]},
        {"id":"Z","role":"backend","write":["src/z"]}
    ]);
    let plan_file = ws.join("tasks.json");
    fs::write(&plan_file, serde_json::to_string(&plan).unwrap()).unwrap();

    let (val, raw) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--file",
            plan_file.to_str().unwrap(),
            "--cwd",
            ws.to_str().unwrap(),
            "--save",
            "--run-id",
            "run-save",
            "--plan-rev",
            "2",
            "--json",
        ],
    );
    assert_eq!(val["completeness"], "partial");
    assert_eq!(val["data"]["plan_rev"], 2);
    let cycles: Vec<&str> = val["data"]["graph"]["cycle_members"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(cycles.contains(&"C1") && cycles.contains(&"C2"));
    assert!(
        val["data"]["graph"]["anomalous_tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "C1")
    );
    let batches = val["data"]["batches"].as_array().unwrap();
    assert!(
        batches
            .iter()
            .any(|b| b["tasks"].as_array().unwrap().iter().any(|t| t == "Z"))
    );
    assert!(!batches.iter().any(|b| {
        let ids = b["tasks"].as_array().unwrap();
        ids.iter().any(|t| t == "A") && ids.iter().any(|t| t == "B")
    }));
    let ro_batch = batches.iter().find(|b| {
        let ids = b["tasks"].as_array().unwrap();
        ids.iter().any(|t| t == "C") && ids.iter().any(|t| t == "D")
    });
    assert!(
        ro_batch.is_some(),
        "read-only sharing tasks C and D should share a batch: {raw}"
    );
    assert!(diag_codes(&val).contains(&"missing_scope".to_string()));

    let saved_path = ws.join(".preen/flow/runs/run-save/plans/2.json");
    let saved_raw = fs::read_to_string(&saved_path).unwrap();
    assert!(!saved_raw.contains("SECRET_PROMPT_A"));
    assert!(!saved_raw.contains("SECRET_PROMPT_B"));
    assert_eq!(
        val["data"]["saved_plan_path"]
            .as_str()
            .unwrap()
            .replace('\\', "/"),
        saved_path.to_str().unwrap().replace('\\', "/")
    );

    // 目录包含与多工作树重叠
    let overlap_plan = serde_json::json!([
        {"id":"P1","role":"backend","write":["src/dir"]},
        {"id":"P2","role":"backend","write":["src/dir/sub"]},
        {"id":"W1","role":"backend","write":["src/w.rs"],"workspace_id":"wt1"},
        {"id":"W2","role":"backend","write":["src/w.rs"],"workspace_id":"wt2"}
    ]);
    let overlap_file = ws.join("overlap.json");
    fs::write(&overlap_file, overlap_plan.to_string()).unwrap();
    let (ov, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--file",
            overlap_file.to_str().unwrap(),
            "--cwd",
            ws.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(diag_codes(&ov).contains(&"worktree_merge_overlap".to_string()));
    assert!(ov["data"]["batches"].as_array().unwrap().iter().any(|b| {
        b["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "write_write")
    }));

    // --previous 计算 needs_recheck 并向下游传播
    let prev = serde_json::json!([
        {"id":"X","role":"backend","write":["src/x"],"prompt":"old"},
        {"id":"Y","role":"backend","deps":["X"],"write":["src/y"]},
        {"id":"K","role":"backend","write":["src/k"]}
    ]);
    let curr = serde_json::json!([
        {"id":"X","role":"backend","write":["src/x2"],"prompt":"new"},
        {"id":"Y","role":"backend","deps":["X"],"write":["src/y"]},
        {"id":"K","role":"backend","write":["src/k"]}
    ]);
    let prev_f = ws.join("prev.json");
    let curr_f = ws.join("curr.json");
    fs::write(&prev_f, prev.to_string()).unwrap();
    fs::write(&curr_f, curr.to_string()).unwrap();
    let (diff_val, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--file",
            curr_f.to_str().unwrap(),
            "--previous",
            prev_f.to_str().unwrap(),
            "--cwd",
            ws.to_str().unwrap(),
            "--json",
        ],
    );
    let recheck = diff_val["data"]["needs_recheck"].as_array().unwrap();
    assert!(recheck.iter().any(|v| v == "X") && recheck.iter().any(|v| v == "Y"));
    assert!(!recheck.iter().any(|v| v == "K"));
}

#[test]
fn flow_task_plan_width_modes_and_zero_capacity() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_path_buf();
    let plan = serde_json::json!([
        {"id":"T1","role":"backend","model":"m1","write":["src/t1"]},
        {"id":"T2","role":"backend","model":"m1","write":["src/t2"]},
        {"id":"T3","role":"backend","model":"m2","write":["src/t3"]},
        {"id":"T4","role":"backend","model":"m2","write":["src/t4"]}
    ]);
    let pf = ws.join("tasks.json");
    fs::write(&pf, plan.to_string()).unwrap();
    let p = pf.to_str().unwrap();
    let w = ws.to_str().unwrap();

    let (lite, _) = task_ok_json(
        &ws,
        &[
            "flow", "task", "plan", "--file", p, "--cwd", w, "--mode", "lite", "--json",
        ],
    );
    assert!(
        lite["data"]["batches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["tasks"].as_array().unwrap().len() <= 1)
    );

    let (std_v, _) = task_ok_json(
        &ws,
        &[
            "flow", "task", "plan", "--file", p, "--cwd", w, "--mode", "std", "--json",
        ],
    );
    assert!(
        std_v["data"]["batches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["tasks"].as_array().unwrap().len() <= 2)
    );

    let (mixed, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--file",
            p,
            "--cwd",
            w,
            "--mode",
            "spec",
            "--slots",
            "3",
            "--max-parallel",
            "2",
            "--model-cap",
            "m1=1",
            "--account-cap",
            "acct1=2",
            "--model-account",
            "m1=acct1",
            "--active",
            "1",
            "--json",
        ],
    );
    assert!(
        mixed["data"]["batches"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["width_limit"].as_u64().unwrap() <= 2)
    );

    let (zero, _) = task_ok_json(
        &ws,
        &[
            "flow", "task", "plan", "--file", p, "--cwd", w, "--slots", "0", "--json",
        ],
    );
    assert!(diag_codes(&zero).contains(&"zero_capacity".to_string()));
    assert!(
        !zero["data"]["host_direct_suggestions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(zero["completeness"], "partial");
}

#[test]
fn flow_task_record_dedup_conflict_and_list_views() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_path_buf();
    let w = ws.to_str().unwrap();

    let ev1 = serde_json::json!({
        "source_id":"s1","event_id":"e1","kind":"task.dispatched",
        "occurred_at":"2026-12-01T00:00:01Z",
        "payload":{"task_id":"T1","attempt":1,"instance_id":"inst-a"}
    });
    let ev2 = serde_json::json!({
        "source_id":"s2","event_id":"e2","kind":"task.dispatched",
        "occurred_at":"2026-12-01T00:00:02Z",
        "payload":{"task_id":"T1","attempt":1,"instance_id":"inst-b"}
    });
    let (r1, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &ev1.to_string(),
            "--json",
        ],
    );
    assert_eq!(r1["data"]["outcome"], "recorded");
    assert_eq!(r1["completeness"], "complete");
    task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &ev2.to_string(),
            "--json",
        ],
    );

    // 同内容去重
    let (dup, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &ev1.to_string(),
            "--json",
        ],
    );
    assert_eq!(dup["data"]["outcome"], "deduplicated");

    // 异内容冲突且原件不被覆盖
    let orig_path = r1["data"]["path"].as_str().unwrap().to_string();
    let orig_before = fs::read_to_string(&orig_path).unwrap();
    let conflict_ev = serde_json::json!({
        "source_id":"s1","event_id":"e1","kind":"task.dispatched",
        "occurred_at":"2026-12-01T00:00:09Z",
        "payload":{"task_id":"T1","attempt":1,"instance_id":"inst-other"}
    });
    let (conf, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &conflict_ev.to_string(),
            "--json",
        ],
    );
    assert_eq!(conf["data"]["outcome"], "conflict");
    assert_eq!(conf["completeness"], "partial");
    assert!(diag_codes(&conf).contains(&"event_conflict".to_string()));
    assert_eq!(fs::read_to_string(&orig_path).unwrap(), orig_before);

    // run_id 不一致拒绝
    let mut explicit_rid = ev1.clone();
    explicit_rid["run_id"] = serde_json::json!("run-ev");
    let bad = task_test_cli(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "other",
            "--cwd",
            w,
            "--event",
            &explicit_rid.to_string(),
            "--json",
        ],
    );
    assert!(!bad.status.success());

    // 派发 attempt 2 后 attempt 1 迟到回报，只更新旧尝试
    let disp2 = serde_json::json!({
        "source_id":"s1","event_id":"e3","kind":"task.dispatched",
        "occurred_at":"2026-12-01T00:00:10Z",
        "payload":{"task_id":"T1","attempt":2,"instance_id":"inst-c"}
    });
    let late_rep = serde_json::json!({
        "source_id":"s1","event_id":"e4","kind":"task.reported",
        "occurred_at":"2026-12-01T00:00:20Z",
        "payload":{"task_id":"T1","attempt":1,"receipt_path":"workers/T1/1/result.json","files":["src/a"]}
    });
    task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &disp2.to_string(),
            "--json",
        ],
    );
    task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &late_rep.to_string(),
            "--json",
        ],
    );

    // 仅有派发无事件回报：只展示 last_observed_at，不断言死亡
    let only_disp = serde_json::json!({
        "source_id":"s1","event_id":"e5","kind":"task.dispatched",
        "occurred_at":"2026-12-01T01:00:00Z",
        "payload":{"task_id":"T2","attempt":1,"instance_id":"inst-z"}
    });
    task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &only_disp.to_string(),
            "--json",
        ],
    );

    let (list, raw) = task_ok_json(
        &ws,
        &[
            "flow", "task", "list", "--run-id", "run-ev", "--cwd", w, "--json",
        ],
    );
    let tasks = list["data"]["tasks"].as_array().unwrap();
    let t1 = tasks.iter().find(|t| t["task_id"] == "T1").unwrap();
    let a1 = t1["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["attempt"] == 1)
        .unwrap();
    let a2 = t1["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["attempt"] == 2)
        .unwrap();
    assert_eq!(a1["duplicate_claim"], true);
    assert_eq!(a1["instances"].as_array().unwrap().len(), 2);
    assert_eq!(a1["status"], "reported");
    assert_eq!(a2["status"], "dispatched");
    assert!(
        a1["ambiguity_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "late_receipt_for_superseded_attempt")
    );
    let t2 = tasks.iter().find(|t| t["task_id"] == "T2").unwrap();
    assert_eq!(t2["attempts"][0]["status"], "dispatched");
    assert_eq!(
        t2["attempts"][0]["last_observed_at"],
        "2026-12-01T01:00:00Z"
    );
    assert!(!raw.contains("进程死亡") && !raw.contains("process_dead"));
}

#[test]
fn flow_task_ready_is_read_only_and_join_detects_oob_and_ambiguity() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let art = ws.join(".preen/flow/my-run");
    fs::create_dir_all(&art).unwrap();
    let plan = serde_json::json!([
        {"id":"T1","role":"backend","write":["allowed","shared.rs"]},
        {"id":"T2","role":"backend","write":["src/b"]},
        {"id":"T3","role":"backend","write":["src/c"]},
        {"id":"T4","role":"backend","write":["shared.rs"]},
        {"id":"T5","role":"backend","deps":["T3"],"write":["src/d"]}
    ]);
    fs::write(art.join("tasks.json"), plan.to_string()).unwrap();
    let write_receipt = |tid: &str, att: u32, files: serde_json::Value| {
        let d = art.join("workers").join(tid).join(att.to_string());
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("result.json"),
            serde_json::json!({"files": files}).to_string(),
        )
        .unwrap();
    };
    write_receipt(
        "T1",
        1,
        serde_json::json!(["allowed/a.rs", "outside_dir/x.txt", "shared.rs"]),
    );
    write_receipt("T2", 1, serde_json::json!(["src/b1.rs"]));
    write_receipt("T2", 2, serde_json::json!(["src/b2.rs"]));
    write_receipt("T4", 1, serde_json::json!(["shared.rs"]));
    fs::write(
        art.join("join.json"),
        serde_json::json!({"sources":{},"test_focus":"unit,smoke"}).to_string(),
    )
    .unwrap();

    let w = ws.to_str().unwrap();
    let a = art.to_str().unwrap();
    let before = snapshot_tree(&ws);
    let (ready, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "ready",
            "--cwd",
            w,
            "--artifact-dir",
            a,
            "--json",
        ],
    );
    let after = snapshot_tree(&ws);
    assert_eq!(before, after, "flow task ready must be strictly read-only");
    assert!(
        ready["data"]["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T3" || v == "T1")
    );

    let (join, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "join",
            "--cwd",
            w,
            "--artifact-dir",
            a,
            "--json",
        ],
    );
    assert!(
        join["data"]["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T3")
    );
    assert!(
        join["data"]["ambiguous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T2")
    );
    assert!(
        join["data"]["selected_attempts"].get("T2").is_none(),
        "must not silently pick last attempt"
    );
    assert!(
        join["data"]["out_of_scope_writes"]["T1"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "outside_dir/x.txt")
    );
    assert!(join["data"]["file_conflicts"].get("shared.rs").is_some());
    assert!(
        join["data"]["suggested_test_focus"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "smoke")
    );

    let (joined, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "join",
            "--cwd",
            w,
            "--artifact-dir",
            a,
            "--selected",
            "T2=2",
            "--record",
            "--run-id",
            "my-run",
            "--source-id",
            "tester",
            "--event-id",
            "je-1",
            "--integrated-workspace",
            "wt-main",
            "--json",
        ],
    );
    assert_eq!(joined["data"]["selected_attempts"]["T2"], 2);
    assert!(
        !joined["data"]["ambiguous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T2")
    );
    assert_eq!(joined["data"]["record_outcome"], "recorded");

    let events_dir = ws.join(".preen/flow/runs/my-run/events");
    let recorded: Vec<serde_json::Value> = fs::read_dir(&events_dir)
        .unwrap()
        .flatten()
        .map(|e| serde_json::from_str(&fs::read_to_string(e.path()).unwrap()).unwrap())
        .collect();
    let je = recorded
        .iter()
        .find(|e| e["kind"] == "join.recorded")
        .expect("join.recorded event persisted");
    assert_eq!(je["payload"]["sources"]["T2"], 2);
    assert_eq!(je["payload"]["integrated_workspace"], "wt-main");
}

fn task_stdin_json(proj: &Path, args: &[&str], body: &str) -> (serde_json::Value, String) {
    use std::io::Write;
    let tag = proj.file_name().and_then(|s| s.to_str()).unwrap_or("ws");
    let base = proj
        .parent()
        .unwrap_or(proj)
        .join(format!(".cli-env-{tag}"));
    let home = base.join("home");
    let cfg = base.join("cfg");
    let data = base.join("data");
    for d in [&home, &cfg, &data] {
        fs::create_dir_all(d).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_preen"))
        .args(args)
        .env("PREEN_HOME_DIR", &home)
        .env("PREEN_CONFIG_DIR", &cfg)
        .env("PREEN_DATA_DIR", &data)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn preen cli");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "command {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8(out.stdout).unwrap();
    let val: serde_json::Value = serde_json::from_str(&raw).unwrap();
    (val, raw)
}

fn record_flow_event(ws: &str, run_id: &str, event: &serde_json::Value) {
    task_ok_json(
        Path::new(ws),
        &[
            "flow",
            "task",
            "record",
            "--run-id",
            run_id,
            "--cwd",
            ws,
            "--event",
            &event.to_string(),
            "--json",
        ],
    );
}

fn write_task_receipt(art: &Path, tid: &str, dir_name: &str, files: serde_json::Value) {
    let d = art.join("workers").join(tid).join(dir_name);
    fs::create_dir_all(&d).unwrap();
    fs::write(
        d.join("result.json"),
        serde_json::json!({"files": files}).to_string(),
    )
    .unwrap();
}

#[test]
fn flow_task_plan_rev_dedup_paths_symlink_and_width_regressions() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    let w = ws.to_str().unwrap();

    // 1. 对象 plan_rev 透传 + --save 落盘到 plans/5.json + 诊断无重复
    let obj_plan = serde_json::json!({
        "plan_rev": 5,
        "tasks": [{"id":"T","role":"backend","write":["src/t.rs"]}]
    });
    let (pv, _) = task_stdin_json(
        &ws,
        &[
            "flow", "task", "plan", "--stdin", "--cwd", w, "--save", "--run-id", "r-rev", "--json",
        ],
        &obj_plan.to_string(),
    );
    assert_eq!(pv["data"]["plan_rev"], 5);
    assert!(ws.join(".preen/flow/runs/r-rev/plans/5.json").is_file());
    // 显式 --plan-rev 优先于对象 plan_rev
    let (pv_override, _) = task_stdin_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--stdin",
            "--cwd",
            w,
            "--plan-rev",
            "8",
            "--json",
        ],
        &obj_plan.to_string(),
    );
    assert_eq!(pv_override["data"]["plan_rev"], 8);

    let bad_graph = serde_json::json!([
        {"id":"A","role":"backend","write":["src/a1.rs"]},
        {"id":"A","role":"backend","write":["src/a2.rs"]},
        {"id":"M","role":"backend","deps":["NOPE"],"write":["src/m.rs"]},
        {"id":"S","role":"backend","deps":["S"],"write":["src/s.rs"]},
        {"id":"C1","role":"backend","deps":["C2"],"write":["src/c1.rs"]},
        {"id":"C2","role":"backend","deps":["C1"],"write":["src/c2.rs"]}
    ]);
    let (bg, _) = task_stdin_json(
        &ws,
        &["flow", "task", "plan", "--stdin", "--cwd", w, "--json"],
        &bad_graph.to_string(),
    );
    let codes = diag_codes(&bg);
    for code in [
        "duplicate_task_id",
        "missing_dependency",
        "self_loop",
        "dependency_cycle",
    ] {
        assert_eq!(
            codes.iter().filter(|c| c.as_str() == code).count(),
            1,
            "code {code} count wrong: {codes:?}"
        );
    }

    // 2. 多级不存在路径不截断：真实 src/new_c/foo.rs vs src/new_c/bar.rs
    let paths_plan = serde_json::json!([
        {"id":"C","role":"backend","write":["src/new_c/foo.rs"]},
        {"id":"D","role":"backend","write":["src/new_c/bar.rs"]}
    ]);
    let (pp, _) = task_stdin_json(
        &ws,
        &["flow", "task", "plan", "--stdin", "--cwd", w, "--json"],
        &paths_plan.to_string(),
    );
    let tasks = pp["data"]["tasks"].as_array().unwrap();
    let c_task = tasks.iter().find(|t| t["id"] == "C").unwrap();
    let d_task = tasks.iter().find(|t| t["id"] == "D").unwrap();
    assert_eq!(c_task["write_paths"][0], "src/new_c/foo.rs");
    assert_eq!(d_task["write_paths"][0], "src/new_c/bar.rs");
    assert_ne!(c_task["task_digest"], d_task["task_digest"]);
    assert!(
        pp["data"]["batches"].as_array().unwrap().iter().any(|b| {
            let ids = b["tasks"].as_array().unwrap();
            ids.iter().any(|t| t == "C") && ids.iter().any(|t| t == "D")
        }),
        "C and D should run in the same batch: {pp}"
    );

    let prev_p = ws.join("prev_a.json");
    fs::write(
        &prev_p,
        serde_json::json!([{"id":"A","role":"backend","write":["src/new_a/foo.rs"]}]).to_string(),
    )
    .unwrap();
    let curr_a = serde_json::json!([{"id":"A","role":"backend","write":["src/new_a/bar.rs"]}]);
    let (pdiff, _) = task_stdin_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--stdin",
            "--previous",
            prev_p.to_str().unwrap(),
            "--cwd",
            w,
            "--json",
        ],
        &curr_a.to_string(),
    );
    assert!(
        pdiff["data"]["plan_diff"]["changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "A")
    );
    assert!(
        pdiff["data"]["needs_recheck"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "A")
    );

    let art_oob = ws.join("art-oob");
    fs::create_dir_all(&art_oob).unwrap();
    fs::write(art_oob.join("tasks.json"), curr_a.to_string()).unwrap();
    write_task_receipt(
        &art_oob,
        "A",
        "1",
        serde_json::json!(["src/new_a/unauthorized.rs"]),
    );
    let (jo, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "join",
            "--cwd",
            w,
            "--artifact-dir",
            art_oob.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        jo["data"]["out_of_scope_writes"]["A"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "src/new_a/unauthorized.rs")
    );

    // 3. symlink_escape 不读取根外目录条目名
    #[cfg(unix)]
    {
        let outside = dir.path().join("outside-secret");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("TopSecretName.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("escape_link")).unwrap();
        let sym_plan = serde_json::json!([{"id":"L","role":"backend","write":["escape_link/topsecretname.txt"]}]);
        let (sv, sraw) = task_stdin_json(
            &ws,
            &["flow", "task", "plan", "--stdin", "--cwd", w, "--json"],
            &sym_plan.to_string(),
        );
        assert!(diag_codes(&sv).contains(&"symlink_escape".to_string()));
        assert!(!diag_codes(&sv).contains(&"case_variant".to_string()));
        assert!(
            !sraw.contains("TopSecretName.txt"),
            "must not leak outside entry name: {sraw}"
        );
        assert!(
            sv["data"]["tasks"][0]["uncertain_scopes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "escape_link/topsecretname.txt")
        );
    }

    // 4. scope_missing 遵守拓扑顺序且单独成批
    let sm_plan = serde_json::json!([
        {"id":"A","role":"backend","write":["src/a.rs"]},
        {"id":"B","role":"backend","deps":["A"]}
    ]);
    let (sm, _) = task_stdin_json(
        &ws,
        &["flow", "task", "plan", "--stdin", "--cwd", w, "--json"],
        &sm_plan.to_string(),
    );
    let sm_batches = sm["data"]["batches"].as_array().unwrap();
    let idx_a = sm_batches
        .iter()
        .position(|b| b["tasks"].as_array().unwrap().iter().any(|t| t == "A"))
        .unwrap();
    let idx_b = sm_batches
        .iter()
        .position(|b| b["tasks"].as_array().unwrap().iter().any(|t| t == "B"))
        .unwrap();
    assert!(
        idx_a < idx_b,
        "A batch {idx_a} must precede B batch {idx_b}"
    );
    assert_eq!(sm_batches[idx_b]["tasks"].as_array().unwrap().len(), 1);

    // 5. 宽度与 observed_active
    let m_plan = serde_json::json!([
        {"id":"M1","role":"backend","model":"m1","write":["src/m1.rs"]},
        {"id":"M2","role":"backend","model":"m1","write":["src/m2.rs"]}
    ]);
    let (zero_m, _) = task_stdin_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--stdin",
            "--model-cap",
            "m1=0",
            "--active",
            "3",
            "--cwd",
            w,
            "--json",
        ],
        &m_plan.to_string(),
    );
    assert_eq!(zero_m["data"]["batches"][0]["width_limit"], 0);
    assert_eq!(
        zero_m["data"]["batches"][0]["tasks"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(zero_m["data"]["observed_active"], 3);

    let (acct, _) = task_stdin_json(
        &ws,
        &[
            "flow",
            "task",
            "plan",
            "--stdin",
            "--account-cap",
            "ac1=1",
            "--model-account",
            "m1=ac1",
            "--active",
            "3",
            "--cwd",
            w,
            "--json",
        ],
        &m_plan.to_string(),
    );
    assert_eq!(acct["data"]["batches"][0]["width_limit"], 1);
    assert_eq!(
        acct["data"]["batches"][0]["tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(acct["data"]["observed_active"], 3);
}

#[test]
fn flow_task_merge_selected_and_join_ambiguity_regressions() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let art = ws.join("art");
    fs::create_dir_all(&art).unwrap();
    let w = ws.to_str().unwrap();
    let a = art.to_str().unwrap();

    // 6. task.reported + 一致 result.json 合并无假歧义；不一致则报 legacy_and_event_receipt
    let plan6 = serde_json::json!([
        {"id":"A","role":"backend","write":["src/a.rs"]},
        {"id":"B","role":"backend","deps":["A"],"write":["src/b.rs"]}
    ]);
    fs::write(art.join("tasks.json"), plan6.to_string()).unwrap();
    write_task_receipt(&art, "A", "1", serde_json::json!(["src/a.rs"]));
    record_flow_event(
        w,
        "r-merge",
        &serde_json::json!({
            "source_id":"s1","event_id":"rep-a1","kind":"task.reported",
            "occurred_at":"2026-12-01T00:00:05Z",
            "payload":{"task_id":"A","attempt":1,"receipt_path":"workers/A/1/result.json","files":["src/a.rs"]}
        }),
    );
    let (l_ok, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "list",
            "--run-id",
            "r-merge",
            "--cwd",
            w,
            "--artifact-dir",
            a,
            "--json",
        ],
    );
    let a_view = l_ok["data"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == "A")
        .unwrap();
    let a_att = &a_view["attempts"][0];
    assert_eq!(a_att["status"], "reported");
    assert_eq!(a_att["ambiguous"], false);
    assert!(
        !a_att["ambiguity_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "legacy_and_event_receipt")
    );

    let (r_ok, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "ready",
            "--run-id",
            "r-merge",
            "--cwd",
            w,
            "--artifact-dir",
            a,
            "--json",
        ],
    );
    assert!(
        r_ok["data"]["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "B"),
        "B should be ready: {r_ok}"
    );

    let (j_ok, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "join",
            "--run-id",
            "r-merge",
            "--cwd",
            w,
            "--artifact-dir",
            a,
            "--json",
        ],
    );
    assert_eq!(j_ok["data"]["selected_attempts"]["A"], 1);
    assert!(
        !j_ok["data"]["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "A")
    );
    assert!(
        !j_ok["data"]["ambiguous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "A")
    );

    write_task_receipt(&art, "A", "1", serde_json::json!(["src/other.rs"]));
    let (l_bad, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "task",
            "list",
            "--run-id",
            "r-merge",
            "--cwd",
            w,
            "--artifact-dir",
            a,
            "--json",
        ],
    );
    let a_bad = l_bad["data"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == "A")
        .unwrap();
    assert!(
        a_bad["attempts"][0]["ambiguity_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r == "legacy_and_event_receipt")
    );

    // 7. ready --selected 仅 task.dispatched（未回报）不放行后继
    let ws7 = dir.path().join("ws7");
    let art7 = ws7.join("art");
    fs::create_dir_all(&art7).unwrap();
    fs::write(art7.join("tasks.json"), plan6.to_string()).unwrap();
    record_flow_event(
        ws7.to_str().unwrap(),
        "r-sel",
        &serde_json::json!({
            "source_id":"s1","event_id":"disp-a1","kind":"task.dispatched",
            "occurred_at":"2026-12-01T00:00:01Z",
            "payload":{"task_id":"A","attempt":1,"instance_id":"inst-1"}
        }),
    );
    let (r_sel, _) = task_ok_json(
        &ws7,
        &[
            "flow",
            "task",
            "ready",
            "--run-id",
            "r-sel",
            "--selected",
            "A=1",
            "--cwd",
            ws7.to_str().unwrap(),
            "--artifact-dir",
            art7.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        !r_sel["data"]["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "B")
    );
    assert!(diag_codes(&r_sel).contains(&"adopted_attempt_not_reported".to_string()));

    // 8a. 序号别名目录 workers/T/01 与 workers/T/1
    let ws8 = dir.path().join("ws8");
    let art8 = ws8.join("art");
    fs::create_dir_all(&art8).unwrap();
    fs::write(
        art8.join("tasks.json"),
        serde_json::json!([{"id":"T","role":"backend","write":["src/t.rs"]}]).to_string(),
    )
    .unwrap();
    write_task_receipt(&art8, "T", "01", serde_json::json!(["src/t.rs"]));
    write_task_receipt(&art8, "T", "1", serde_json::json!(["src/t.rs"]));
    let (j_alias, _) = task_ok_json(
        &ws8,
        &[
            "flow",
            "task",
            "join",
            "--cwd",
            ws8.to_str().unwrap(),
            "--artifact-dir",
            art8.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        j_alias["data"]["ambiguous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T")
    );
    assert!(
        !j_alias["data"]["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T")
    );
    assert_eq!(j_alias["completeness"], "partial");
    let alias_codes = diag_codes(&j_alias);
    assert!(alias_codes.contains(&"ambiguous_attempt_dir".to_string()));
    assert!(alias_codes.contains(&"ambiguous_receipt".to_string()));

    // 8b. 双实例重复认领 task.dispatched + 回报
    record_flow_event(
        ws8.to_str().unwrap(),
        "r-dup",
        &serde_json::json!({
            "source_id":"s1","event_id":"d1","kind":"task.dispatched",
            "occurred_at":"2026-12-01T00:00:01Z",
            "payload":{"task_id":"T","attempt":1,"instance_id":"inst-a"}
        }),
    );
    record_flow_event(
        ws8.to_str().unwrap(),
        "r-dup",
        &serde_json::json!({
            "source_id":"s2","event_id":"d2","kind":"task.dispatched",
            "occurred_at":"2026-12-01T00:00:02Z",
            "payload":{"task_id":"T","attempt":1,"instance_id":"inst-b"}
        }),
    );
    record_flow_event(
        ws8.to_str().unwrap(),
        "r-dup",
        &serde_json::json!({
            "source_id":"s1","event_id":"rep1","kind":"task.reported",
            "occurred_at":"2026-12-01T00:00:03Z",
            "payload":{"task_id":"T","attempt":1,"files":["src/t.rs"]}
        }),
    );
    let art8_clean = ws8.join("art-clean");
    fs::create_dir_all(&art8_clean).unwrap();
    fs::write(
        art8_clean.join("tasks.json"),
        serde_json::json!([{"id":"T","role":"backend","write":["src/t.rs"]}]).to_string(),
    )
    .unwrap();
    let (l_dup, _) = task_ok_json(
        &ws8,
        &[
            "flow",
            "task",
            "list",
            "--run-id",
            "r-dup",
            "--cwd",
            ws8.to_str().unwrap(),
            "--artifact-dir",
            art8_clean.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(diag_codes(&l_dup).contains(&"duplicate_dispatch_claim".to_string()));
    let (j_dup, _) = task_ok_json(
        &ws8,
        &[
            "flow",
            "task",
            "join",
            "--run-id",
            "r-dup",
            "--cwd",
            ws8.to_str().unwrap(),
            "--artifact-dir",
            art8_clean.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        j_dup["data"]["ambiguous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T")
    );
    assert!(
        !j_dup["data"]["missing"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "T")
    );
    assert_eq!(j_dup["completeness"], "partial");
}

#[test]
fn flow_task_round2_edge_case_regressions() {
    // B1: 同一 attempt 两条等价 task.reported（路径分隔符与顺序不同 + 补充字段）不产生歧义
    let dir_b1 = tempfile::tempdir().unwrap();
    let ws_b1 = dir_b1.path().join("ws");
    let art_b1 = ws_b1.join("art");
    fs::create_dir_all(&art_b1).unwrap();
    fs::write(
        art_b1.join("tasks.json"),
        serde_json::json!([
            {"id":"A","role":"backend","write":["src/a.rs","src/b.rs"]}
        ])
        .to_string(),
    )
    .unwrap();
    let w_b1 = ws_b1.to_str().unwrap();
    record_flow_event(
        w_b1,
        "r-b1",
        &serde_json::json!({
            "source_id":"s1","event_id":"b1-r1","kind":"task.reported",
            "occurred_at":"2026-12-01T00:00:01Z",
            "payload":{"task_id":"A","attempt":1,"files":["src/a.rs","src/b.rs"]}
        }),
    );
    record_flow_event(
        w_b1,
        "r-b1",
        &serde_json::json!({
            "source_id":"s1","event_id":"b1-r2","kind":"task.reported",
            "occurred_at":"2026-12-01T00:00:02Z",
            "payload":{"task_id":"A","attempt":1,"files":["src\\b.rs","src/a.rs"],"why":"done","ac":"AC-01"}
        }),
    );
    let a_b1 = art_b1.to_str().unwrap();
    let (l_b1, _) = task_ok_json(
        &ws_b1,
        &[
            "flow",
            "task",
            "list",
            "--run-id",
            "r-b1",
            "--cwd",
            w_b1,
            "--artifact-dir",
            a_b1,
            "--json",
        ],
    );
    let a_b1_view = l_b1["data"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == "A")
        .unwrap();
    assert_eq!(a_b1_view["attempts"][0]["status"], "reported");
    assert_eq!(
        a_b1_view["attempts"][0]["ambiguous"], false,
        "B1 attempt must not be ambiguous: {a_b1_view}"
    );
    let (j_b1, _) = task_ok_json(
        &ws_b1,
        &[
            "flow",
            "task",
            "join",
            "--run-id",
            "r-b1",
            "--cwd",
            w_b1,
            "--artifact-dir",
            a_b1,
            "--json",
        ],
    );
    assert_eq!(j_b1["data"]["selected_attempts"]["A"], 1);
    assert!(
        !j_b1["data"]["ambiguous"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "A")
    );

    // B2: 纯 legacy result.json 标记 failed -> list=failed，join 不选中，ready 不计 completed 也不放行下游
    let dir_b2 = tempfile::tempdir().unwrap();
    let ws_b2 = dir_b2.path().join("ws");
    let art_b2 = ws_b2.join("art");
    fs::create_dir_all(&art_b2).unwrap();
    fs::write(
        art_b2.join("tasks.json"),
        serde_json::json!([
            {"id":"A","role":"backend","write":["src/a.rs"]},
            {"id":"B","role":"backend","deps":["A"],"write":["src/b.rs"]}
        ])
        .to_string(),
    )
    .unwrap();
    let d_b2 = art_b2.join("workers/A/1");
    fs::create_dir_all(&d_b2).unwrap();
    fs::write(
        d_b2.join("result.json"),
        serde_json::json!({
            "id":"A","status":"failed","files":["src/a.rs"],"root_cause":"compile error"
        })
        .to_string(),
    )
    .unwrap();
    let w_b2 = ws_b2.to_str().unwrap();
    let a_b2 = art_b2.to_str().unwrap();
    let (l_b2, _) = task_ok_json(
        &ws_b2,
        &[
            "flow",
            "task",
            "list",
            "--cwd",
            w_b2,
            "--artifact-dir",
            a_b2,
            "--json",
        ],
    );
    let a_b2_view = l_b2["data"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == "A")
        .unwrap();
    assert_eq!(a_b2_view["attempts"][0]["status"], "failed");
    let (j_b2, _) = task_ok_json(
        &ws_b2,
        &[
            "flow",
            "task",
            "join",
            "--cwd",
            w_b2,
            "--artifact-dir",
            a_b2,
            "--json",
        ],
    );
    assert!(
        j_b2["data"]["selected_attempts"].get("A").is_none(),
        "B2 failed A must not be selected: {j_b2}"
    );
    let (r_b2, _) = task_ok_json(
        &ws_b2,
        &[
            "flow",
            "task",
            "ready",
            "--cwd",
            w_b2,
            "--artifact-dir",
            a_b2,
            "--json",
        ],
    );
    assert!(
        !r_b2["data"]["completed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "A")
    );
    assert!(
        !r_b2["data"]["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "B")
    );

    // B3: 仅 D.prompt 变化且 A/D 回执携带旧 plan_digest，--previous 下 needs_recheck 只含 D 不含 A
    let dir_b3 = tempfile::tempdir().unwrap();
    let ws_b3 = dir_b3.path().join("ws");
    let art_b3 = ws_b3.join("art");
    fs::create_dir_all(&art_b3).unwrap();
    let prev_b3 = serde_json::json!([
        {"id":"A","role":"backend","write":["src/a.rs"],"prompt":"sameA"},
        {"id":"D","role":"backend","write":["src/d.rs"],"prompt":"oldD"}
    ]);
    let curr_b3 = serde_json::json!([
        {"id":"A","role":"backend","write":["src/a.rs"],"prompt":"sameA"},
        {"id":"D","role":"backend","write":["src/d.rs"],"prompt":"newD"}
    ]);
    let prev_f_b3 = dir_b3.path().join("prev.json");
    let curr_f_b3 = dir_b3.path().join("curr.json");
    fs::write(&prev_f_b3, prev_b3.to_string()).unwrap();
    fs::write(&curr_f_b3, curr_b3.to_string()).unwrap();
    fs::write(art_b3.join("tasks.json"), curr_b3.to_string()).unwrap();
    let w_b3 = ws_b3.to_str().unwrap();
    let (p_prev, _) = task_ok_json(
        &ws_b3,
        &[
            "flow",
            "task",
            "plan",
            "--file",
            prev_f_b3.to_str().unwrap(),
            "--cwd",
            w_b3,
            "--json",
        ],
    );
    let old_digest = p_prev["data"]["plan_digest"].as_str().unwrap().to_string();
    record_flow_event(
        w_b3,
        "r-b3",
        &serde_json::json!({
            "source_id":"s1","event_id":"b3-a1","kind":"task.reported",
            "occurred_at":"2026-12-01T00:00:01Z",
            "payload":{"task_id":"A","attempt":1,"files":["src/a.rs"],"plan_digest":old_digest}
        }),
    );
    record_flow_event(
        w_b3,
        "r-b3",
        &serde_json::json!({
            "source_id":"s1","event_id":"b3-d1","kind":"task.reported",
            "occurred_at":"2026-12-01T00:00:02Z",
            "payload":{"task_id":"D","attempt":1,"files":["src/d.rs"],"plan_digest":old_digest}
        }),
    );
    let (j_b3, _) = task_ok_json(
        &ws_b3,
        &[
            "flow",
            "task",
            "join",
            "--run-id",
            "r-b3",
            "--file",
            curr_f_b3.to_str().unwrap(),
            "--previous",
            prev_f_b3.to_str().unwrap(),
            "--cwd",
            w_b3,
            "--artifact-dir",
            art_b3.to_str().unwrap(),
            "--json",
        ],
    );
    let recheck_b3 = j_b3["data"]["needs_recheck"].as_array().unwrap();
    assert!(
        !recheck_b3.iter().any(|v| v == "A"),
        "B3 A must not need recheck: {j_b3}"
    );
    assert!(
        recheck_b3.iter().any(|v| v == "D"),
        "B3 D must need recheck: {j_b3}"
    );

    // B4: model-cap m1=0 时 A 与下游 B 均进入 deferred_for_capacity 且有涉及 B 的诊断
    let dir_b4 = tempfile::tempdir().unwrap();
    let ws_b4 = dir_b4.path().join("ws");
    let plan_b4 = serde_json::json!([
        {"id":"A","role":"backend","model":"m1","write":["src/a.rs"]},
        {"id":"B","role":"backend","model":"m1","deps":["A"],"write":["src/b.rs"]}
    ]);
    let (p_b4, _) = task_stdin_json(
        &ws_b4,
        &[
            "flow",
            "task",
            "plan",
            "--stdin",
            "--model-cap",
            "m1=0",
            "--cwd",
            ws_b4.to_str().unwrap(),
            "--json",
        ],
        &plan_b4.to_string(),
    );
    assert!(
        p_b4["data"]["batches"].as_array().unwrap().iter().any(|b| {
            b["deferred_for_capacity"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "B")
        }),
        "B4 B must be deferred_for_capacity: {p_b4}"
    );
    assert!(
        p_b4["diagnostics"].as_array().unwrap().iter().any(|d| {
            d["scope"].as_str().unwrap_or("").contains('B')
                || d["message"].as_str().unwrap_or("").contains('B')
        }),
        "B4 must have diagnostic involving B: {p_b4}"
    );

    // S2: scope_missing 单任务在 --slots 0 下无执行批，M 落入 width_limit=0 批次的 deferred_for_capacity
    let dir_s2 = tempfile::tempdir().unwrap();
    let ws_s2 = dir_s2.path().join("ws");
    let plan_s2 = serde_json::json!([{"id":"M","role":"backend"}]);
    let (p_s2, _) = task_stdin_json(
        &ws_s2,
        &[
            "flow",
            "task",
            "plan",
            "--stdin",
            "--slots",
            "0",
            "--cwd",
            ws_s2.to_str().unwrap(),
            "--json",
        ],
        &plan_s2.to_string(),
    );
    let batches_s2 = p_s2["data"]["batches"].as_array().unwrap();
    assert!(
        batches_s2
            .iter()
            .all(|b| b["tasks"].as_array().unwrap().is_empty())
    );
    assert!(
        batches_s2.iter().any(|b| {
            b["width_limit"] == 0
                && b["deferred_for_capacity"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t == "M")
        }),
        "S2 M must be deferred in width_limit=0 batch: {p_s2}"
    );

    // S1: 仅 legacy result.json 自动选中尝试时，join --record 事件 payload.sources 落盘实际选用集合
    let dir_s1 = tempfile::tempdir().unwrap();
    let ws_s1 = dir_s1.path().join("ws");
    let art_s1 = ws_s1.join("art");
    fs::create_dir_all(&art_s1).unwrap();
    fs::write(
        art_s1.join("tasks.json"),
        serde_json::json!([
            {"id":"A","role":"backend","write":["src/a.rs"]}
        ])
        .to_string(),
    )
    .unwrap();
    write_task_receipt(&art_s1, "A", "1", serde_json::json!(["src/a.rs"]));
    let (j_s1, _) = task_ok_json(
        &ws_s1,
        &[
            "flow",
            "task",
            "join",
            "--run-id",
            "r-s1",
            "--record",
            "--event-id",
            "ev-s1",
            "--cwd",
            ws_s1.to_str().unwrap(),
            "--artifact-dir",
            art_s1.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(j_s1["data"]["selected_attempts"]["A"], 1);
    let events_s1 = ws_s1.join(".preen/flow/runs/r-s1/events");
    let recorded_s1: Vec<serde_json::Value> = fs::read_dir(&events_s1)
        .unwrap()
        .flatten()
        .map(|e| serde_json::from_str(&fs::read_to_string(e.path()).unwrap()).unwrap())
        .collect();
    let ev_s1 = recorded_s1
        .iter()
        .find(|e| e["kind"] == "join.recorded" && e["event_id"] == "ev-s1")
        .expect("S1 join.recorded event persisted");
    assert_eq!(ev_s1["payload"]["sources"], serde_json::json!({"A": 1}));
}

#[test]
fn flow_task_review_round3_regressions() {
    // R1: downstream_fanout 与下游更多的根任务优先调度
    let dir_r1 = tempfile::tempdir().unwrap();
    let ws_r1 = dir_r1.path().join("ws");
    fs::create_dir_all(&ws_r1).unwrap();
    let plan_r1 = serde_json::json!([
        {"id":"A","role":"backend","write":["src/a.rs"]},
        {"id":"Z","role":"backend","write":["src/z.rs"]},
        {"id":"Z1","role":"backend","deps":["Z"],"write":["src/z1.rs"]},
        {"id":"Z2","role":"backend","deps":["Z1"],"write":["src/z2.rs"]}
    ]);
    let (p_r1, _) = task_stdin_json(
        &ws_r1,
        &[
            "flow",
            "task",
            "plan",
            "--stdin",
            "--cwd",
            ws_r1.to_str().unwrap(),
            "--json",
        ],
        &plan_r1.to_string(),
    );
    assert_eq!(p_r1["data"]["graph"]["downstream_fanout"]["A"], 0);
    assert_eq!(p_r1["data"]["graph"]["downstream_fanout"]["Z"], 2);
    let ordered_r1: Vec<&str> = p_r1["data"]["batches"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|b| {
            b["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str())
        })
        .collect();
    assert!(
        ordered_r1.iter().position(|id| *id == "Z") < ordered_r1.iter().position(|id| *id == "A")
    );

    // R2: A/1 迟到 reported + A/2 dispatched -> A 仍 dispatched 且 B 未就绪
    let dir_r2 = tempfile::tempdir().unwrap();
    let ws_r2 = dir_r2.path().join("ws");
    let art_r2 = ws_r2.join("art");
    fs::create_dir_all(&art_r2).unwrap();
    fs::write(
        art_r2.join("tasks.json"),
        serde_json::json!([
            {"id":"A","role":"backend","write":["src/a.rs"]},
            {"id":"B","role":"backend","deps":["A"],"write":["src/b.rs"]}
        ])
        .to_string(),
    )
    .unwrap();
    let w_r2 = ws_r2.to_str().unwrap();
    record_flow_event(
        w_r2,
        "r-r2",
        &serde_json::json!({
            "source_id":"s1","event_id":"r2-d2","kind":"task.dispatched",
            "occurred_at":"2026-12-23T00:03:00Z",
            "payload":{"task_id":"A","attempt":2,"instance_id":"i2"}
        }),
    );
    record_flow_event(
        w_r2,
        "r-r2",
        &serde_json::json!({
            "source_id":"s1","event_id":"r2-r1","kind":"task.reported",
            "occurred_at":"2026-12-23T00:05:00Z",
            "payload":{"task_id":"A","attempt":1,"files":["src/a.rs"]}
        }),
    );
    let (l_r2, _) = task_ok_json(
        &ws_r2,
        &[
            "flow",
            "task",
            "list",
            "--run-id",
            "r-r2",
            "--cwd",
            w_r2,
            "--artifact-dir",
            art_r2.to_str().unwrap(),
            "--json",
        ],
    );
    let a_r2 = l_r2["data"]["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == "A")
        .unwrap();
    assert_eq!(a_r2["status"], "dispatched", "R2 task A status: {l_r2}");
    let (rd_r2, _) = task_ok_json(
        &ws_r2,
        &[
            "flow",
            "task",
            "ready",
            "--run-id",
            "r-r2",
            "--cwd",
            w_r2,
            "--artifact-dir",
            art_r2.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        !rd_r2["data"]["completed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "A")
    );
    assert!(
        !rd_r2["data"]["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "B")
    );

    // R3: A/1 reported + A/2 failed，--selected A=2 不放行 B 且报 adopted_attempt_not_reported
    record_flow_event(
        w_r2,
        "r-r3",
        &serde_json::json!({
            "source_id":"s1","event_id":"r3-r1","kind":"task.reported",
            "occurred_at":"2026-12-23T00:01:00Z",
            "payload":{"task_id":"A","attempt":1,"files":["src/a.rs"]}
        }),
    );
    record_flow_event(
        w_r2,
        "r-r3",
        &serde_json::json!({
            "source_id":"s1","event_id":"r3-f2","kind":"task.failed",
            "occurred_at":"2026-12-23T00:02:00Z",
            "payload":{"task_id":"A","attempt":2,"root_cause":"boom"}
        }),
    );
    let (rd_r3, _) = task_ok_json(
        &ws_r2,
        &[
            "flow",
            "task",
            "ready",
            "--run-id",
            "r-r3",
            "--selected",
            "A=2",
            "--cwd",
            w_r2,
            "--artifact-dir",
            art_r2.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        !rd_r3["data"]["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "B")
    );
    assert!(diag_codes(&rd_r3).contains(&"adopted_attempt_not_reported".to_string()));

    // R4: Src/ 与 src/ 并存时大小写保留、可同批并行、digest 不同
    let dir_r4 = tempfile::tempdir().unwrap();
    let ws_r4 = dir_r4.path().join("ws");
    fs::create_dir_all(ws_r4.join("Src")).unwrap();
    fs::create_dir_all(ws_r4.join("src")).unwrap();
    fs::write(ws_r4.join("Src/a.rs"), "pub fn upper() {}\n").unwrap();
    fs::write(ws_r4.join("src/a.rs"), "pub fn lower() {}\n").unwrap();
    if fs::read_to_string(ws_r4.join("Src/a.rs")).unwrap() == "pub fn upper() {}\n" {
        let (p_r4, _) = task_stdin_json(
            &ws_r4,
            &[
                "flow",
                "task",
                "plan",
                "--stdin",
                "--cwd",
                ws_r4.to_str().unwrap(),
                "--json",
            ],
            &serde_json::json!([
                {"id":"U","role":"backend","write":["Src/a.rs"]},
                {"id":"L","role":"backend","write":["src/a.rs"]}
            ])
            .to_string(),
        );
        let tasks_r4 = p_r4["data"]["tasks"].as_array().unwrap();
        let u_r4 = tasks_r4.iter().find(|t| t["id"] == "U").unwrap();
        let l_r4 = tasks_r4.iter().find(|t| t["id"] == "L").unwrap();
        assert_eq!(u_r4["write_paths"][0], "Src/a.rs");
        assert_eq!(l_r4["write_paths"][0], "src/a.rs");
        assert_ne!(u_r4["task_digest"], l_r4["task_digest"]);
        assert!(p_r4["data"]["batches"].as_array().unwrap().iter().any(|b| {
            let ids = b["tasks"].as_array().unwrap();
            ids.iter().any(|t| t == "U") && ids.iter().any(|t| t == "L")
        }));
    }

    // R6: 直接文件软链与父目录软链越界均拒绝且报 tasks_symlink_escape
    #[cfg(unix)]
    {
        let dir_r6 = tempfile::tempdir().unwrap();
        let ws_r6 = dir_r6.path().join("ws");
        fs::create_dir_all(ws_r6.join(".preen/flow")).unwrap();
        let outside_dir = dir_r6.path().join("outside");
        fs::create_dir_all(&outside_dir).unwrap();
        let secret_plan = serde_json::json!([{"id":"SECRET_OUTSIDE_TASK","role":"backend","write":["src/secret.rs"]}]).to_string();
        let outside_file = outside_dir.join("secret_tasks.json");
        fs::write(&outside_file, &secret_plan).unwrap();
        fs::create_dir_all(ws_r6.join(".preen/flow/sym-test")).unwrap();
        std::os::unix::fs::symlink(&outside_file, ws_r6.join(".preen/flow/sym-test/tasks.json"))
            .unwrap();
        let out_r6a = task_test_cli(
            &ws_r6,
            &[
                "flow",
                "task",
                "plan",
                "--slug",
                "sym-test",
                "--cwd",
                ws_r6.to_str().unwrap(),
            ],
        );
        assert!(!out_r6a.status.success(), "R6 file symlink must fail");
        let err_r6a = String::from_utf8_lossy(&out_r6a.stderr);
        assert!(
            err_r6a.contains("tasks_symlink_escape"),
            "R6 stderr: {err_r6a}"
        );
        assert!(!String::from_utf8_lossy(&out_r6a.stdout).contains("SECRET_OUTSIDE_TASK"));

        fs::write(outside_dir.join("tasks.json"), &secret_plan).unwrap();
        std::os::unix::fs::symlink(&outside_dir, ws_r6.join(".preen/flow/sym-parent")).unwrap();
        let out_r6b = task_test_cli(
            &ws_r6,
            &[
                "flow",
                "task",
                "plan",
                "--slug",
                "sym-parent",
                "--cwd",
                ws_r6.to_str().unwrap(),
            ],
        );
        assert!(!out_r6b.status.success(), "R6 parent symlink must fail");
        let err_r6b = String::from_utf8_lossy(&out_r6b.stderr);
        assert!(
            err_r6b.contains("tasks_symlink_escape"),
            "R6 parent stderr: {err_r6b}"
        );
    }

    // R7: plans/1.json 损坏时 list 不吞错，报 plan_load_error 且 completeness=partial
    let dir_r7 = tempfile::tempdir().unwrap();
    let ws_r7 = dir_r7.path().join("ws");
    let plans_r7 = ws_r7.join(".preen/flow/runs/r-corrupt/plans");
    fs::create_dir_all(&plans_r7).unwrap();
    fs::write(plans_r7.join("1.json"), "{broken").unwrap();
    let w_r7 = ws_r7.to_str().unwrap();
    record_flow_event(
        w_r7,
        "r-corrupt",
        &serde_json::json!({
            "source_id":"s1","event_id":"r7-d1","kind":"task.dispatched",
            "occurred_at":"2026-12-23T00:01:00Z",
            "payload":{"task_id":"A","attempt":1}
        }),
    );
    let (l_r7, _) = task_ok_json(
        &ws_r7,
        &[
            "flow",
            "task",
            "list",
            "--run-id",
            "r-corrupt",
            "--cwd",
            w_r7,
            "--json",
        ],
    );
    assert_eq!(l_r7["completeness"], "partial");
    assert!(diag_codes(&l_r7).contains(&"plan_load_error".to_string()));

    // R8: 自环任务 S 在 ready 中 anomalous=["S"] 且 self_loop 诊断恰好 1 次
    let dir_r8 = tempfile::tempdir().unwrap();
    let ws_r8 = dir_r8.path().join("ws");
    fs::create_dir_all(&ws_r8).unwrap();
    let (r_r8, _) = task_stdin_json(
        &ws_r8,
        &[
            "flow",
            "task",
            "ready",
            "--stdin",
            "--cwd",
            ws_r8.to_str().unwrap(),
            "--json",
        ],
        &serde_json::json!([{"id":"S","role":"backend","deps":["S"],"write":["src/s.rs"]}])
            .to_string(),
    );
    assert_eq!(r_r8["data"]["anomalous"], serde_json::json!(["S"]));
    assert_eq!(r_r8["completeness"], "partial");
    assert_eq!(
        diag_codes(&r_r8)
            .iter()
            .filter(|c| c.as_str() == "self_loop")
            .count(),
        1
    );
}

// ---------------------------------------------------------------------------
// flow snapshot 端到端测试
// ---------------------------------------------------------------------------

fn snap_git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .expect("run git fixture command");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn snap_git_commit(dir: &std::path::Path) {
    snap_git(dir, &["add", "-A"]);
    snap_git(
        dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "fixture",
        ],
    );
}

fn find_snap_entry<'a>(snap: &'a serde_json::Value, path: &str) -> &'a serde_json::Value {
    snap["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == path)
        .unwrap_or_else(|| panic!("missing entry {path} in {snap}"))
}

fn entry_paths<'a>(snap: &'a serde_json::Value, out: &mut Vec<&'a str>) {
    for e in snap["entries"].as_array().unwrap() {
        if let Some(p) = e["path"].as_str() {
            out.push(p);
        }
    }
}

#[test]
#[cfg(unix)]
fn flow_snapshot_capture_git_dirty_staged_edit_untracked_delete_symlink_mode_and_readonly_index() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    snap_git(&ws, &["init", "-q"]);
    let w = ws.to_str().unwrap();

    // 空仓无 HEAD -> head == null
    let (empty, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "capture", "--point", "baseline", "--root", w, "--cwd", w, "--json",
        ],
    );
    assert_eq!(empty["data"]["snapshot"]["head"], serde_json::Value::Null);
    assert_eq!(empty["data"]["snapshot"]["root_kind"], "git");

    fs::write(ws.join("tracked.txt"), "v1\n").unwrap();
    fs::write(ws.join("staged.txt"), "s1\n").unwrap();
    fs::write(ws.join("exec.sh"), "#!/bin/sh\n").unwrap();
    fs::write(ws.join("wt_del.txt"), "gone\n").unwrap();
    fs::set_permissions(ws.join("exec.sh"), fs::Permissions::from_mode(0o644)).unwrap();
    snap_git_commit(&ws);

    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "TOP_SECRET_OUTSIDE_CONTENT").unwrap();
    symlink(&secret, ws.join("link_out")).unwrap();

    fs::write(ws.join("staged.txt"), "s2\n").unwrap();
    snap_git(&ws, &["add", "staged.txt"]);
    fs::write(ws.join("staged.txt"), "s3-edited\n").unwrap();
    fs::write(ws.join("tracked.txt"), "dirty\n").unwrap();
    fs::write(ws.join("untracked.txt"), "new\n").unwrap();
    fs::remove_file(ws.join("wt_del.txt")).unwrap();
    fs::set_permissions(ws.join("exec.sh"), fs::Permissions::from_mode(0o755)).unwrap();

    let index_path = ws.join(".git/index");
    let before_bytes = fs::read(&index_path).unwrap();
    let before_mtime = fs::metadata(&index_path).unwrap().modified().unwrap();

    let (val, raw) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "capture", "--point", "baseline", "--root", w, "--cwd", w,
            "--save", "--run-id", "r-git", "--json",
        ],
    );
    let after_bytes = fs::read(&index_path).unwrap();
    let after_mtime = fs::metadata(&index_path).unwrap().modified().unwrap();
    assert_eq!(before_bytes, after_bytes, ".git/index bytes changed");
    assert_eq!(before_mtime, after_mtime, ".git/index mtime changed");

    let snap = &val["data"]["snapshot"];
    assert!(snap["head"].is_string());
    assert_eq!(find_snap_entry(snap, "tracked.txt")["head_dirty"], true);
    assert!(find_snap_entry(snap, "tracked.txt")["worktree_sha256"].is_string());
    let staged = find_snap_entry(snap, "staged.txt");
    assert!(staged["index_oid"].is_string());
    assert!(staged["worktree_sha256"].is_string());
    assert_eq!(staged["head_dirty"], true);
    assert_eq!(find_snap_entry(snap, "untracked.txt")["head_dirty"], true);
    assert_eq!(find_snap_entry(snap, "wt_del.txt")["kind"], "deleted");
    assert_eq!(find_snap_entry(snap, "exec.sh")["mode"], 0o755);
    let link = find_snap_entry(snap, "link_out");
    assert_eq!(link["kind"], "symlink");
    assert!(link["symlink_target"].is_string());
    assert!(!raw.contains("TOP_SECRET_OUTSIDE_CONTENT"));

    let saved = val["data"]["saved_paths"][0].as_str().unwrap();
    assert!(std::path::Path::new(saved).is_file());
}

#[test]
fn flow_snapshot_capture_nongit_excludes_limits_and_special_chars() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(ws.join(".preen")).unwrap();
    fs::create_dir_all(ws.join("tests")).unwrap();
    fs::write(ws.join(".preen/obs.json"), "{}").unwrap();
    fs::write(ws.join("Cargo.lock"), "lock-content-long").unwrap();
    fs::write(ws.join("tests/cfg.toml"), "k = 1\n").unwrap();
    let special_name = if cfg!(windows) { "a b.txt" } else { "a:b.txt" };
    fs::write(ws.join(special_name), "ab").unwrap();
    fs::write(ws.join("normal.txt"), "normal-content").unwrap();
    let w = ws.to_str().unwrap();

    let (v1, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "capture", "--point", "baseline", "--cwd", w, "--json",
        ],
    );
    let mut paths = Vec::new();
    entry_paths(&v1["data"]["snapshot"], &mut paths);
    assert!(paths.contains(&"Cargo.lock"));
    assert!(paths.contains(&"tests/cfg.toml"));
    assert!(paths.contains(&special_name));
    assert!(!paths.iter().any(|p| p.starts_with(".preen")));

    let (v2, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--max-file-bytes",
            "4",
            "--json",
        ],
    );
    assert_eq!(v2["completeness"], "partial");
    let gaps = v2["data"]["snapshot"]["gaps"].as_array().unwrap();
    assert!(
        gaps.iter().any(|g| g["code"] == "file_too_large"),
        "gaps: {gaps:?}"
    );

    let (v3, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--include",
            "*",
            "--exclude",
            "Cargo.lock",
            "--json",
        ],
    );
    let mut paths3 = Vec::new();
    entry_paths(&v3["data"]["snapshot"], &mut paths3);
    assert!(!paths3.contains(&"Cargo.lock"));
    assert!(paths3.contains(&special_name));

    let (v4, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--include",
            "tests/*",
            "--json",
        ],
    );
    let mut paths4 = Vec::new();
    entry_paths(&v4["data"]["snapshot"], &mut paths4);
    assert_eq!(paths4, vec!["tests/cfg.toml"]);
}

#[test]
fn flow_snapshot_diff_baseline_net_write_set_mode_and_multi_root() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    snap_git(&ws, &["init", "-q"]);
    for f in ["dirty.txt", "mod.txt", "del.txt", "chmod.txt"] {
        fs::write(ws.join(f), format!("init-{f}\n")).unwrap();
    }
    #[cfg(unix)]
    fs::set_permissions(ws.join("chmod.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    snap_git_commit(&ws);
    fs::write(ws.join("dirty.txt"), "dirty-pre-baseline\n").unwrap();
    let w = ws.to_str().unwrap();

    let (b, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--snapshot-id",
            "base",
            "--save",
            "--run-id",
            "r1",
            "--json",
        ],
    );
    assert_eq!(b["data"]["snapshot"]["snapshot_id"], "base");

    fs::write(ws.join("added.txt"), "added\n").unwrap();
    fs::write(ws.join("outside.txt"), "outside\n").unwrap();
    fs::write(ws.join("mod.txt"), "mod-new\n").unwrap();
    fs::remove_file(ws.join("del.txt")).unwrap();
    #[cfg(unix)]
    fs::set_permissions(ws.join("chmod.txt"), fs::Permissions::from_mode(0o755)).unwrap();

    let ws_file = ws.join("ws.json");
    fs::write(
        &ws_file,
        serde_json::json!(["added.txt", "mod.txt", "del.txt"]).to_string(),
    )
    .unwrap();
    let tasks_file = ws.join("tasks.json");
    fs::write(
        &tasks_file,
        serde_json::json!({"tasks":[{"id":"t1","write":["added.txt","mod.txt","del.txt"]}]})
            .to_string(),
    )
    .unwrap();

    let (t, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "integrated",
            "--cwd",
            w,
            "--snapshot-id",
            "to1",
            "--save",
            "--run-id",
            "r1",
            "--baseline",
            "base",
            "--write-set",
            ws_file.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(t["data"]["integrated_diffs"].as_array().unwrap().len(), 1);

    let (d, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            "base",
            "--to",
            "to1",
            "--baseline",
            "base",
            "--run-id",
            "r1",
            "--cwd",
            w,
            "--write-set",
            ws_file.to_str().unwrap(),
            "--tasks-file",
            tasks_file.to_str().unwrap(),
            "--json",
        ],
    );
    let diff = &d["data"]["diff"];
    let added: Vec<&str> = diff["added"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(added.contains(&"added.txt") && added.contains(&"outside.txt"));
    assert!(
        diff["deleted"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("del.txt"))
    );
    let modified: Vec<&str> = diff["modified"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["path"].as_str().unwrap())
        .collect();
    assert!(modified.contains(&"mod.txt"));
    assert!(!modified.contains(&"chmod.txt"));
    #[cfg(unix)]
    assert!(
        diff["mode_changed"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("chmod.txt"))
    );
    assert!(
        diff["baseline_dirty"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("dirty.txt"))
    );
    let net: Vec<&str> = diff["net_changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(net.contains(&"added.txt") && net.contains(&"mod.txt") && net.contains(&"del.txt"));
    assert!(
        !net.contains(&"dirty.txt"),
        "baseline dirty unchanged should not be net change: {net:?}"
    );
    let outside: Vec<&str> = diff["outside_write_set"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(outside.contains(&"outside.txt"));
    #[cfg(unix)]
    assert!(outside.contains(&"chmod.txt"));
    assert!(!outside.contains(&"mod.txt"));
    assert!(diff["author_note"].as_str().unwrap().contains("作者"));

    // 多根 capture + diff
    let r1 = dir.path().join("r1root");
    let r2 = dir.path().join("r2root");
    fs::create_dir_all(&r1).unwrap();
    fs::create_dir_all(&r2).unwrap();
    fs::write(r1.join("f.txt"), "one").unwrap();
    fs::write(r2.join("g.txt"), "two").unwrap();
    let mr1 = format!("r1={}", r1.display());
    let mr2 = format!("r2={}", r2.display());
    let (mc1, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--root",
            &mr1,
            "--root",
            &mr2,
            "--snapshot-id",
            "ms",
            "--save",
            "--run-id",
            "mr",
            "--cwd",
            w,
            "--json",
        ],
    );
    let snaps1 = mc1["data"]["snapshots"].as_array().unwrap();
    assert_eq!(snaps1.len(), 2);
    assert_ne!(snaps1[0]["snapshot_id"], snaps1[1]["snapshot_id"]);

    fs::write(r1.join("f.txt"), "one-changed").unwrap();
    let (mc2, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--root",
            &mr1,
            "--root",
            &mr2,
            "--snapshot-id",
            "ts",
            "--save",
            "--run-id",
            "mr",
            "--cwd",
            w,
            "--json",
        ],
    );
    let p_from1 = &mc1["data"]["saved_paths"][0].as_str().unwrap().to_string();
    let p_from2 = &mc1["data"]["saved_paths"][1].as_str().unwrap().to_string();
    let p_to1 = &mc2["data"]["saved_paths"][0].as_str().unwrap().to_string();
    let p_to2 = &mc2["data"]["saved_paths"][1].as_str().unwrap().to_string();
    let (md, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "diff", "--from", p_from1, "--from", p_from2, "--to", p_to1,
            "--to", p_to2, "--cwd", w, "--json",
        ],
    );
    let diffs = md["data"]["diffs"].as_array().unwrap();
    assert_eq!(diffs.len(), 2);
    assert_eq!(diffs[0]["root_id"], "r1");
    assert_eq!(diffs[1]["root_id"], "r2");
    assert_eq!(diffs[0]["added"].as_array().unwrap().len(), 0);
    assert_eq!(diffs[0]["modified"].as_array().unwrap().len(), 1);
    assert!(
        diffs[0]["author_note"]
            .as_str()
            .unwrap()
            .contains("不从 diff 推断作者")
    );
}

#[test]
fn flow_snapshot_record_dedup_conflict_sensitive_and_manifest_ref() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let w = ws.to_str().unwrap();

    let ev1 = serde_json::json!({
        "source_id": "worker-1", "event_id": "ev-1", "kind": "verify.started",
        "occurred_at": "2026-12-23T10:00:00Z",
        "payload": {"verification_id": "v1"}
    })
    .to_string();
    let (r1, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "record", "--run-id", "run-ev", "--cwd", w, "--event", &ev1,
            "--json",
        ],
    );
    assert_eq!(r1["data"]["outcome"], "recorded");
    let path1 = r1["data"]["path"].as_str().unwrap().to_string();
    let orig_bytes = fs::read(&path1).unwrap();

    let (r2, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "record", "--run-id", "run-ev", "--cwd", w, "--event", &ev1,
            "--json",
        ],
    );
    assert_eq!(r2["data"]["outcome"], "deduplicated");

    let mut ev_conflict: serde_json::Value = serde_json::from_str(&ev1).unwrap();
    ev_conflict["payload"]["exit_code"] = serde_json::json!(1);
    ev_conflict["kind"] = serde_json::json!("verify.finished");
    let (r3, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &ev_conflict.to_string(),
            "--json",
        ],
    );
    assert_eq!(r3["data"]["outcome"], "conflict");
    assert_eq!(r3["completeness"], "partial");
    assert!(diag_codes(&r3).contains(&"event_conflict".to_string()));
    assert_eq!(
        fs::read(&path1).unwrap(),
        orig_bytes,
        "conflict overwrote original event file"
    );

    let ev_fin = serde_json::json!({
        "source_id": "worker-1", "event_id": "ev-2", "kind": "verify.finished",
        "payload": {"verification_id": "v1", "exit_code": 0}
    })
    .to_string();
    let (r4, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "record", "--run-id", "run-ev", "--cwd", w, "--event", &ev_fin,
            "--json",
        ],
    );
    assert_eq!(r4["data"]["outcome"], "recorded");

    let snap_ev = serde_json::json!({
        "source_id": "worker-1", "event_id": "ev-3", "kind": "snapshot.captured",
        "payload": {"snapshot_id": "s1"}
    })
    .to_string();
    let (r5, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "record", "--run-id", "run-ev", "--cwd", w, "--event", &snap_ev,
            "--json",
        ],
    );
    assert_eq!(r5["data"]["outcome"], "recorded");

    for bad_payload in [
        serde_json::json!({"raw_output": "secret logs"}),
        serde_json::json!({"secret": "x"}),
    ] {
        let bad = serde_json::json!({
            "source_id": "s", "event_id": "bad", "kind": "verify.started", "payload": bad_payload
        })
        .to_string();
        let out = task_test_cli(
            &ws,
            &[
                "flow", "snapshot", "record", "--run-id", "run-ev", "--cwd", w, "--event", &bad,
                "--json",
            ],
        );
        assert!(!out.status.success(), "sensitive field must be rejected");
    }

    let mismatched = serde_json::json!({
        "run_id": "other-run", "source_id": "s", "event_id": "e-mis", "kind": "verify.started"
    })
    .to_string();
    let out_m = task_test_cli(
        &ws,
        &[
            "flow",
            "snapshot",
            "record",
            "--run-id",
            "run-ev",
            "--cwd",
            w,
            "--event",
            &mismatched,
            "--json",
        ],
    );
    assert!(!out_m.status.success(), "mismatched run_id must fail");

    let nonexist = dir.path().join("nonexistent-dir");
    let (mr, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--root",
            nonexist.to_str().unwrap(),
            "--cwd",
            w,
            "--manifest-ref",
            "sha256:abc123",
            "--json",
        ],
    );
    assert_eq!(mr["data"]["snapshot"]["root_kind"], "manifest_ref");
    assert_eq!(mr["data"]["snapshot"]["manifest_ref"], "sha256:abc123");
}

#[test]
fn flow_snapshot_status_outcome_freshness_timing_worktree_contract_and_legacy_stamp() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "a1\n").unwrap();
    fs::write(ws.join("b.txt"), "b1\n").unwrap();
    let w = ws.to_str().unwrap();

    for (point, sid) in [
        ("baseline", "base"),
        ("verify_before", "before1"),
        ("verify_after", "after1"),
        ("final", "final1"),
    ] {
        task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                point,
                "--cwd",
                w,
                "--workspace-id",
                "integration-wt",
                "--snapshot-id",
                sid,
                "--save",
                "--run-id",
                "st",
                "--json",
            ],
        );
    }

    let snap_dir = ws.join(".preen/flow/runs/st/snapshots");
    let load_s = |id: &str| -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(snap_dir.join(format!("{id}.json"))).unwrap())
            .unwrap()
    };
    let save_s = |name: &str, mut v: serde_json::Value, start: &str, end: &str| -> String {
        v["scan_started_at"] = serde_json::json!(start);
        v["scan_ended_at"] = serde_json::json!(end);
        let p = dir.path().join(format!("{name}.json"));
        fs::write(&p, serde_json::to_string_pretty(&v).unwrap()).unwrap();
        p.to_str().unwrap().to_string()
    };

    let b_path = save_s(
        "b",
        load_s("base"),
        "2026-12-23T10:00:00Z",
        "2026-12-23T10:00:01Z",
    );
    let before_p = save_s(
        "before1",
        load_s("before1"),
        "2026-12-23T10:00:02Z",
        "2026-12-23T10:00:03Z",
    );
    let after_p = save_s(
        "after1",
        load_s("after1"),
        "2026-12-23T10:00:05Z",
        "2026-12-23T10:00:08Z",
    );
    let final_p = save_s(
        "final1",
        load_s("final1"),
        "2026-12-23T10:00:09Z",
        "2026-12-23T10:00:10Z",
    );

    let good_ev = serde_json::json!({
        "verification_id": "v-good", "command_summary": "cargo test", "exit_code": 0,
        "started_at": "2026-12-23T10:00:04Z", "ended_at": "2026-12-23T10:00:06Z",
        "root_id": "default", "workspace_id": "integration-wt", "scope_version": "v1",
        "input_paths": ["a.txt", "b.txt"], "before_snapshot_id": "before1", "after_snapshot_id": "after1",
        "contract_digest": "cd1"
    });

    let run_status = |evs: &serde_json::Value, extra: &[&str]| -> serde_json::Value {
        let ef = dir.path().join("evs.json");
        fs::write(&ef, serde_json::to_string_pretty(evs).unwrap()).unwrap();
        let mut args = vec!["flow", "snapshot", "status", "--cwd", w];
        for (flag, val) in [
            ("--baseline", b_path.as_str()),
            ("--before", before_p.as_str()),
            ("--after", after_p.as_str()),
            ("--final", final_p.as_str()),
        ] {
            if !extra.contains(&flag) {
                args.push(flag);
                args.push(val);
            }
        }
        args.extend_from_slice(&["--evidence", ef.to_str().unwrap()]);
        args.extend_from_slice(extra);
        args.push("--json");
        task_ok_json(&ws, &args).0
    };

    // 1. 合规 passed + current
    let s1 = run_status(&serde_json::json!([good_ev]), &["--contract-digest", "cd1"]);
    let vs = s1["data"]["verifications"].as_array().unwrap();
    assert_eq!(vs.len(), 1, "v1: {s1}");
    assert_eq!(vs[0]["outcome"], "passed");
    assert_eq!(vs[0]["freshness"], "current", "v1 detail: {s1}");

    // 2. 仅日志无退出码 -> outcome == unknown
    let log_p = dir.path().join("verify.log");
    fs::write(&log_p, "VERDICT: PASS\nsuccess\n").unwrap();
    let mut log_ev = good_ev.clone();
    log_ev["exit_code"] = serde_json::Value::Null;
    log_ev["log_ref"] = serde_json::json!(log_p.to_str().unwrap());
    let s2 = run_status(&serde_json::json!([log_ev]), &[]);
    assert_eq!(s2["data"]["verifications"][0]["outcome"], "unknown");

    // 3. 时序不可比（before.scan_ended_at > verify.started_at）
    let bad_before_p = save_s(
        "bad_before",
        load_s("before1"),
        "2026-12-23T10:00:01Z",
        "2026-12-23T10:00:05Z",
    );
    let s3 = run_status(
        &serde_json::json!([good_ev]),
        &["--before", bad_before_p.as_str()],
    );
    assert_eq!(
        s3["data"]["verifications"][0]["freshness"], "unknown",
        "s3: {s3}"
    );

    // 4. Worker 工作树 workspace_id 不匹配 -> unknown
    let mut wt_ev = good_ev.clone();
    wt_ev["workspace_id"] = serde_json::json!("worker-wt");
    let s4 = run_status(
        &serde_json::json!([wt_ev]),
        &["--workspace-id", "integration-wt"],
    );
    assert_eq!(s4["data"]["verifications"][0]["freshness"], "unknown");

    // 5. 测试后编辑（after 与 final 相关输入变化）与契约摘要变更 -> stale 优先
    let mut after_edit = load_s("final1");
    for e in after_edit["entries"].as_array_mut().unwrap() {
        if e["path"] == "a.txt" {
            e["worktree_sha256"] = serde_json::json!("changed-after-verify");
        }
    }
    let after_edit_p = save_s(
        "final_edit",
        after_edit,
        "2026-12-23T10:00:09Z",
        "2026-12-23T10:00:10Z",
    );
    let mut contract_ev = good_ev.clone();
    contract_ev["contract_digest"] = serde_json::json!("cd-old");
    contract_ev["before_snapshot_id"] = serde_json::json!("missing-before-id");
    let s5 = run_status(
        &serde_json::json!([contract_ev]),
        &["--contract-digest", "cd1", "--final", after_edit_p.as_str()],
    );
    assert_eq!(
        s5["data"]["verifications"][0]["freshness"], "stale",
        "s5: {s5}"
    );
    assert!(
        !s5["data"]["verifications"][0]["unknown_reasons"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // 6. 两个带 input_paths 的检查：只有 A 受影响 stale，B 仍 current
    let mut after_a = load_s("after1");
    after_a["snapshot_id"] = serde_json::json!("after-a-only");
    for e in after_a["entries"].as_array_mut().unwrap() {
        if e["path"] == "a.txt" {
            e["worktree_sha256"] = serde_json::json!("a-edited");
        }
    }
    // 用 CLI 保存或直接写 JSON；直接放进 --after 数组文件供 map 加载
    after_a["scan_started_at"] = serde_json::json!("2026-12-23T10:00:05Z");
    after_a["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:08Z");
    let multi_after = dir.path().join("multi_after.json");
    let orig_after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&after_p).unwrap()).unwrap();
    fs::write(
        &multi_after,
        serde_json::json!({"snapshots": [after_a, orig_after]}).to_string(),
    )
    .unwrap();
    let mut ev_a = good_ev.clone();
    ev_a["verification_id"] = serde_json::json!("check-A");
    ev_a["input_paths"] = serde_json::json!(["a.txt"]);
    ev_a["after_snapshot_id"] = serde_json::json!("after-a-only");
    let mut ev_b = good_ev.clone();
    ev_b["verification_id"] = serde_json::json!("check-B");
    ev_b["input_paths"] = serde_json::json!(["b.txt"]);
    // final 使用 after_a-only 内容但时间点合规
    let mut final_a = after_a.clone();
    final_a["point"] = serde_json::json!("final");
    final_a["snapshot_id"] = serde_json::json!("final-a-only");
    let final_a_p = save_s(
        "final_a",
        final_a,
        "2026-12-23T10:00:09Z",
        "2026-12-23T10:00:10Z",
    );
    let s6 = run_status(
        &serde_json::json!([ev_a, ev_b]),
        &[
            "--after",
            multi_after.to_str().unwrap(),
            "--final",
            final_a_p.as_str(),
        ],
    );
    let v6 = s6["data"]["verifications"].as_array().unwrap();
    assert_eq!(v6[0]["verification_id"], "check-A");
    assert_eq!(v6[0]["freshness"], "stale", "check-A: {s6}");
    assert_eq!(v6[1]["verification_id"], "check-B");
    assert_eq!(v6[1]["freshness"], "current", "check-B: {s6}");

    // 7. 旧 stamp -> legacy_stamp / passed / unknown
    let ad = dir.path().join("artifact");
    fs::create_dir_all(&ad).unwrap();
    fs::write(ad.join("stamp"), "cargo test\n").unwrap();
    fs::write(ad.join("verify.exit"), "0\n").unwrap();
    fs::write(ad.join("verify.log"), "ok\n").unwrap();
    let s7 = run_status(
        &serde_json::json!([good_ev]),
        &["--artifact-dir", ad.to_str().unwrap()],
    );
    assert_eq!(s7["completeness"], "partial");
    let legacy = s7["data"]["verifications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["source"] == "legacy_stamp")
        .expect("legacy verification entry");
    assert_eq!(legacy["outcome"], "passed");
    assert_eq!(legacy["freshness"], "unknown");
    assert_eq!(s7["data"]["summary"]["legacy_count"], 1);

    // 8. --live 只读复核，绝不写 .preen
    let live_dir = dir.path().join("live-ws");
    fs::create_dir_all(&live_dir).unwrap();
    fs::write(live_dir.join("x.txt"), "x").unwrap();
    let (sl, _) = task_ok_json(
        &live_dir,
        &[
            "flow",
            "snapshot",
            "status",
            "--cwd",
            live_dir.to_str().unwrap(),
            "--live",
            "--json",
        ],
    );
    assert_eq!(sl["data"]["live_rechecked"], true);
    assert_eq!(sl["data"]["final_present"], true);
    assert_eq!(sl["completeness"], "unavailable");
    assert!(
        !live_dir.join(".preen").exists(),
        "--live must not create .preen files"
    );
}

// ---------------------------------------------------------------------------
// Independent verification stage (`test`) additions: AC counterexample gaps.
// Existing tests above are intentionally left untouched.
// ---------------------------------------------------------------------------

fn snap_cli_run_in(process_cwd: &std::path::Path, args: &[&str]) -> std::process::Output {
    let tag = process_cwd
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("cwd");
    let base = process_cwd
        .parent()
        .unwrap_or(process_cwd)
        .join(format!(".snap-cli-env-{tag}"));
    for sub in ["home", "cfg", "data"] {
        fs::create_dir_all(base.join(sub)).unwrap();
    }
    Command::new(env!("CARGO_BIN_EXE_preen"))
        .args(args)
        .current_dir(process_cwd)
        .env("PREEN_HOME_DIR", base.join("home"))
        .env("PREEN_CONFIG_DIR", base.join("cfg"))
        .env("PREEN_DATA_DIR", base.join("data"))
        .output()
        .expect("run preen cli with explicit process cwd")
}

fn snap_capture_saved(
    p: &std::path::Path,
    root_spec: &str,
    point: &str,
    sid: &str,
    run_id: &str,
    extra: &[&str],
) -> serde_json::Value {
    let mut args = vec![
        "flow",
        "snapshot",
        "capture",
        "--point",
        point,
        "--root",
        root_spec,
        "--cwd",
        p.to_str().unwrap(),
        "--snapshot-id",
        sid,
        "--save",
        "--run-id",
        run_id,
    ];
    args.extend_from_slice(extra);
    args.push("--json");
    task_ok_json(p, &args).0["data"]["snapshot"].clone()
}

#[test]
fn flow_snapshot_test_diff_write_set_prefix_boundary_and_unpaired_roots() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(ws.join("src/a")).unwrap();
    fs::create_dir_all(ws.join("src/ab")).unwrap();
    fs::write(ws.join("src/a/f.txt"), "1").unwrap();
    fs::write(ws.join("src/ab/f.txt"), "1").unwrap();
    let w = ws.to_str().unwrap();

    task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--snapshot-id",
            "pb",
            "--save",
            "--run-id",
            "pw",
            "--json",
        ],
    );
    fs::write(ws.join("src/a/f.txt"), "2").unwrap();
    fs::write(ws.join("src/ab/f.txt"), "2").unwrap();
    task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "integrated",
            "--cwd",
            w,
            "--snapshot-id",
            "pt",
            "--save",
            "--run-id",
            "pw",
            "--json",
        ],
    );
    let ws_file = dir.path().join("ws_only_a.json");
    fs::write(&ws_file, serde_json::json!(["src/a"]).to_string()).unwrap();

    let (d, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            "pb",
            "--to",
            "pt",
            "--run-id",
            "pw",
            "--cwd",
            w,
            "--write-set",
            ws_file.to_str().unwrap(),
            "--json",
        ],
    );
    let outside: Vec<&str> = d["data"]["diff"]["outside_write_set"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        outside,
        vec!["src/ab/f.txt"],
        "src/a must not match src/ab: {d}"
    );

    // Unpaired root in multi-root diff -> partial + unpaired_root diagnostic.
    let r1 = dir.path().join("mr1");
    let r2 = dir.path().join("mr2");
    fs::create_dir_all(&r1).unwrap();
    fs::create_dir_all(&r2).unwrap();
    fs::write(r1.join("x.txt"), "1").unwrap();
    fs::write(r2.join("y.txt"), "1").unwrap();
    let mr1_spec = format!("r1={}", r1.display());
    let mr2_spec = format!("r2={}", r2.display());
    let s_r1 = snap_capture_saved(&ws, &mr1_spec, "baseline", "mr-a1", "mr-pair", &[]);
    let s_r2 = snap_capture_saved(&ws, &mr2_spec, "baseline", "mr-b1", "mr-pair", &[]);
    let t_r1 = snap_capture_saved(&ws, &mr1_spec, "integrated", "mr-a2", "mr-pair", &[]);
    let from_p = dir.path().join("from_pair.json");
    let to_p = dir.path().join("to_pair.json");
    fs::write(
        &from_p,
        serde_json::json!({"snapshots": [s_r1, s_r2]}).to_string(),
    )
    .unwrap();
    fs::write(&to_p, serde_json::json!({"snapshots": [t_r1]}).to_string()).unwrap();
    let (ud, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            from_p.to_str().unwrap(),
            "--to",
            to_p.to_str().unwrap(),
            "--cwd",
            w,
            "--json",
        ],
    );
    assert_eq!(ud["completeness"], "partial", "{ud}");
    assert!(
        diag_codes(&ud).contains(&"unpaired_root".to_string()),
        "{ud}"
    );
    assert_eq!(ud["data"]["diffs"].as_array().unwrap().len(), 1);

    // scope_version mismatch -> incomparable + partial even via CLI.
    let mut t_scope = snap_capture_saved(&ws, &mr1_spec, "integrated", "mr-a3", "mr-pair", &[]);
    t_scope["scope_version"] = serde_json::json!("v2");
    let ts_p = dir.path().join("to_scope.json");
    fs::write(&ts_p, serde_json::to_string(&t_scope).unwrap()).unwrap();
    let f_r1_p = dir.path().join("from_r1.json");
    fs::write(&f_r1_p, serde_json::to_string(&s_r1).unwrap()).unwrap();
    let (sd, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            f_r1_p.to_str().unwrap(),
            "--to",
            ts_p.to_str().unwrap(),
            "--cwd",
            w,
            "--json",
        ],
    );
    assert_eq!(sd["completeness"], "partial");
    assert!(
        !sd["data"]["diffs"][0]["incomparable"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn flow_snapshot_test_record_all_sensitive_keys_event_filters_and_cli_guards() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let w = ws.to_str().unwrap();

    for (idx, key) in [
        "Env",
        "ENVIRONMENT",
        "Raw_Output",
        "TRANSCRIPT",
        "Secret",
        "tOkEn",
        "PassWord",
        "API_KEY",
        "Secrets",
    ]
    .iter()
    .copied()
    .enumerate()
    {
        let ev = serde_json::json!({
            "source_id": "s", "event_id": format!("bad-{idx}"), "kind": "verify.started",
            "payload": {"nested": [{"deeper": {key: "should-not-persist"}}]}
        });
        let out = task_test_cli(
            &ws,
            &[
                "flow",
                "snapshot",
                "record",
                "--run-id",
                "rsec",
                "--cwd",
                w,
                "--event",
                &ev.to_string(),
                "--json",
            ],
        );
        assert!(
            !out.status.success(),
            "sensitive key {key} must be rejected"
        );
    }
    let ev_dir = ws.join(".preen/flow/runs/rsec/events");
    let recorded_count = fs::read_dir(&ev_dir).map(|rd| rd.count()).unwrap_or(0);
    assert_eq!(
        recorded_count, 0,
        "rejected sensitive events must not write files"
    );

    // Non-dot-prefixed .tmp.* files and task.*/join.recorded events are ignored without error.
    fs::create_dir_all(&ev_dir).unwrap();
    fs::write(ev_dir.join("event.tmp.42.json"), b"{broken").unwrap();
    for (i, kind) in ["task.dispatched", "join.recorded"].iter().enumerate() {
        let ev = serde_json::json!({
            "schema_version": "advisory-v1", "run_id": "rsec", "source_id": "flow",
            "event_id": format!("other-{i}"), "kind": kind,
            "occurred_at": "2026-12-23T10:00:00Z", "recorded_at": "2026-12-23T10:00:01Z", "payload": {}
        });
        fs::write(ev_dir.join(format!("other-{i}.json")), ev.to_string()).unwrap();
    }
    let (st, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "status", "--run-id", "rsec", "--cwd", w, "--json",
        ],
    );
    assert_eq!(st["completeness"], "unavailable");
    let codes = diag_codes(&st);
    assert!(codes.contains(&"no_evidence".to_string()), "{codes:?}");
    assert!(
        !codes.contains(&"event_parse_error".to_string()),
        "{codes:?}"
    );

    // Parameter guards: --save / --record-event without --run-id, unsafe run_id, unsafe snapshot slug.
    for extra in [vec!["--save"], vec!["--record-event"]] {
        let mut args = vec![
            "flow", "snapshot", "capture", "--point", "baseline", "--cwd", w,
        ];
        args.extend(extra);
        args.push("--json");
        assert!(
            !task_test_cli(&ws, &args).status.success(),
            "missing --run-id must fail"
        );
    }
    assert!(
        !task_test_cli(
            &ws,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                "baseline",
                "--cwd",
                w,
                "--save",
                "--run-id",
                "../escape",
                "--json"
            ],
        )
        .status
        .success()
    );
    let (snap_only, _) = task_ok_json(
        &ws,
        &[
            "flow", "snapshot", "capture", "--point", "baseline", "--cwd", w, "--json",
        ],
    );
    let sp = dir.path().join("plain_snap.json");
    fs::write(
        &sp,
        serde_json::to_string(&snap_only["data"]["snapshot"]).unwrap(),
    )
    .unwrap();
    let traversal_ev = serde_json::json!({
        "verification_id": "vt", "exit_code": 0, "root_id": "default",
        "before_snapshot_id": "../outside/snap"
    });
    let te_p = dir.path().join("trav_ev.json");
    fs::write(&te_p, traversal_ev.to_string()).unwrap();
    assert!(
        !task_test_cli(
            &ws,
            &[
                "flow",
                "snapshot",
                "status",
                "--cwd",
                w,
                "--run-id",
                "rsec",
                "--before",
                "../outside/snap",
                "--evidence",
                te_p.to_str().unwrap(),
                "--json"
            ],
        )
        .status
        .success(),
        "path traversal in snapshot slug must fail"
    );

    // Existing absolute path containing '=' must not be split.
    let eq_dir = dir.path().join("abs=eq");
    fs::create_dir_all(&eq_dir).unwrap();
    fs::write(eq_dir.join("f.txt"), "v").unwrap();
    let (eqv, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--root",
            eq_dir.to_str().unwrap(),
            "--cwd",
            w,
            "--json",
        ],
    );
    assert!(find_snap_entry(&eqv["data"]["snapshot"], "f.txt")["worktree_sha256"].is_string());
    let _ = sp;
}

#[test]
#[cfg(unix)]
fn flow_snapshot_test_git_rm_submodule_perm_denied_and_scan_change_gaps() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let g = dir.path().join("gitws");
    fs::create_dir_all(&g).unwrap();
    snap_git(&g, &["init", "-q"]);
    fs::write(g.join("idxdel.txt"), "a").unwrap();
    fs::write(g.join("wtdel.txt"), "b").unwrap();
    snap_git_commit(&g);
    snap_git(&g, &["rm", "-q", "idxdel.txt"]);
    fs::remove_file(g.join("wtdel.txt")).unwrap();
    snap_git(
        &g,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,0123456789012345678901234567890123456789,subm",
        ],
    );
    let idx_p = g.join(".git/index");
    let idx_bytes = fs::read(&idx_p).unwrap();
    let idx_mtime = fs::metadata(&idx_p).unwrap().modified().unwrap();
    let (v, _) = task_ok_json(
        &g,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--root",
            g.to_str().unwrap(),
            "--cwd",
            g.to_str().unwrap(),
            "--save",
            "--run-id",
            "gr",
            "--json",
        ],
    );
    assert_eq!(fs::read(&idx_p).unwrap(), idx_bytes);
    assert_eq!(fs::metadata(&idx_p).unwrap().modified().unwrap(), idx_mtime);
    assert_eq!(v["completeness"], "partial");
    let snap = &v["data"]["snapshot"];
    assert_eq!(
        find_snap_entry(snap, "idxdel.txt")["deleted_state"],
        "index_deleted"
    );
    assert_eq!(
        find_snap_entry(snap, "wtdel.txt")["deleted_state"],
        "worktree_deleted"
    );
    assert_eq!(find_snap_entry(snap, "subm")["kind"], "submodule");
    assert_eq!(snap["submodules"].as_array().unwrap().len(), 1);
    assert!(
        snap["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "submodule_uncovered")
    );

    // Permission-denied directory yields read_error gap + partial.
    let pd = dir.path().join("perm");
    fs::create_dir_all(pd.join("locked")).unwrap();
    fs::write(pd.join("locked/s.txt"), "secret").unwrap();
    fs::set_permissions(pd.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let out = task_test_cli(
        &pd,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--root",
            pd.to_str().unwrap(),
            "--cwd",
            pd.to_str().unwrap(),
            "--json",
        ],
    );
    fs::set_permissions(pd.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(out.status.success());
    let pv: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(pv["completeness"], "partial");
    assert!(
        pv["data"]["snapshot"]["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "read_error" && g["path"] == "locked")
    );

    // Scan-time metadata changes are recorded in changed_during_scan + gaps with Partial.
    let sd_dir = dir.path().join("scan");
    fs::create_dir_all(&sd_dir).unwrap();
    let big_p = sd_dir.join("big.bin");
    fs::write(&big_p, vec![65u8; 16 * 1024 * 1024]).unwrap();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_writer = stop.clone();
    let touch_path = big_p.clone();
    let writer = std::thread::spawn(move || {
        while !stop_writer.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = fs::OpenOptions::new()
                .write(true)
                .open(&touch_path)
                .and_then(|f| f.set_modified(std::time::SystemTime::now()));
        }
    });
    let mut observed: Option<serde_json::Value> = None;
    for _ in 0..12 {
        let out = task_test_cli(
            &sd_dir,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                "baseline",
                "--root",
                sd_dir.to_str().unwrap(),
                "--cwd",
                sd_dir.to_str().unwrap(),
                "--json",
            ],
        );
        if out.status.success() {
            let j: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            if j["data"]["snapshot"]["changed_during_scan"]
                .as_array()
                .map(|a| !a.is_empty())
                .unwrap_or(false)
            {
                observed = Some(j);
                break;
            }
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();
    let cj = observed.expect("concurrent metadata updates must trigger changed_during_scan");
    assert_eq!(cj["completeness"], "partial");
    assert!(
        cj["data"]["snapshot"]["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "changed_during_scan")
    );
}

#[test]
fn flow_snapshot_test_status_outcome_timing_mapping_and_changed_during_scan_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "a1").unwrap();
    fs::write(ws.join("b.txt"), "b1").unwrap();
    let w = ws.to_str().unwrap();
    for (point, sid) in [
        ("baseline", "base"),
        ("verify_before", "b"),
        ("verify_after", "a"),
        ("final", "f"),
    ] {
        snap_capture_saved(&ws, w, point, sid, "tm", &[]);
    }
    let sdir = ws.join(".preen/flow/runs/tm/snapshots");
    let load_s = |id: &str| -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(sdir.join(format!("{id}.json"))).unwrap()).unwrap()
    };
    let write_variant = |name: &str, v: &serde_json::Value| -> String {
        let p = dir.path().join(format!("{name}.json"));
        fs::write(&p, serde_json::to_string(v).unwrap()).unwrap();
        p.to_str().unwrap().to_string()
    };
    let mut bj = load_s("b");
    bj["scan_started_at"] = serde_json::json!("2026-12-23T10:00:00Z");
    bj["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:01Z");
    let bp = write_variant("b_ok", &bj);
    let mut aj = load_s("a");
    aj["scan_started_at"] = serde_json::json!("2026-12-23T10:00:05Z");
    aj["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:06Z");
    let ap = write_variant("a_ok", &aj);
    let mut fj = load_s("f");
    fj["scan_started_at"] = serde_json::json!("2026-12-23T10:00:08Z");
    fj["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:09Z");
    let fp = write_variant("f_ok", &fj);

    let base_ev = serde_json::json!({
        "verification_id": "v", "command_summary": "test", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": "default", "scope_version": "v1",
        "before_snapshot_id": "b", "after_snapshot_id": "a"
    });
    let eval = |ev: &serde_json::Value,
                b_path: &str,
                a_path: &str,
                f_path: &str,
                extra: &[&str]|
     -> serde_json::Value {
        let ef = dir.path().join("ev_one.json");
        fs::write(
            &ef,
            serde_json::to_string(&serde_json::json!([ev])).unwrap(),
        )
        .unwrap();
        let mut args = vec![
            "flow",
            "snapshot",
            "status",
            "--cwd",
            w,
            "--before",
            b_path,
            "--after",
            a_path,
            "--evidence",
            ef.to_str().unwrap(),
        ];
        if f_path != "-" {
            args.extend_from_slice(&["--final", f_path]);
        }
        args.extend_from_slice(extra);
        args.push("--json");
        task_ok_json(&ws, &args).0["data"]["verifications"][0].clone()
    };

    // after.scan_ended_at < ev.ended_at
    let mut a_bad = aj.clone();
    a_bad["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:03Z");
    let ab_p = write_variant("a_early", &a_bad);
    let v1 = eval(&base_ev, &bp, &ab_p, &fp, &[]);
    assert_eq!(
        v1["freshness"], "unknown",
        "after earlier than ev end must be unknown: {v1}"
    );

    // final.scan_started_at < after.scan_ended_at
    let mut f_bad = fj.clone();
    f_bad["scan_started_at"] = serde_json::json!("2026-12-23T10:00:05.5Z");
    let fb_p = write_variant("f_early", &f_bad);
    let v2 = eval(&base_ev, &bp, &ap, &fb_p, &[]);
    assert_eq!(v2["freshness"], "unknown", "{v2}");

    // Missing/invalid evidence timestamps and inverted evidence interval
    let mut ev_bad_s = base_ev.clone();
    ev_bad_s["started_at"] = serde_json::json!("not-rfc3339");
    assert_eq!(eval(&ev_bad_s, &bp, &ap, &fp, &[])["freshness"], "unknown");
    let mut ev_no_e = base_ev.clone();
    ev_no_e["ended_at"] = serde_json::Value::Null;
    assert_eq!(eval(&ev_no_e, &bp, &ap, &fp, &[])["freshness"], "unknown");
    let mut ev_inv = base_ev.clone();
    ev_inv["started_at"] = serde_json::json!("2026-12-23T10:00:04.5Z");
    assert_eq!(eval(&ev_inv, &bp, &ap, &fp, &[])["freshness"], "unknown");

    // Outcomes: interrupted without exit -> unknown; not_run -> not_run; interrupted with exit 0 -> unknown.
    let mut inter = base_ev.clone();
    inter["explicit_status"] = serde_json::json!("interrupted");
    inter["exit_code"] = serde_json::Value::Null;
    assert_eq!(eval(&inter, &bp, &ap, &fp, &[])["outcome"], "unknown");
    let mut nr = base_ev.clone();
    nr["explicit_status"] = serde_json::json!("not_run");
    assert_eq!(eval(&nr, &bp, &ap, &fp, &[])["outcome"], "not_run");
    let mut inter0 = inter.clone();
    inter0["exit_code"] = serde_json::json!(0);
    assert_eq!(eval(&inter0, &bp, &ap, &fp, &[])["outcome"], "unknown");

    // Post-test content edit while before snapshot is missing -> Stale priority + unknown_reasons kept.
    let mut f_mod = fj.clone();
    for e in f_mod["entries"].as_array_mut().unwrap() {
        if e["path"] == "a.txt" {
            e["worktree_sha256"] = serde_json::json!("different-after-verify");
        }
    }
    let f_mod_p = write_variant("f_modified", &f_mod);
    let mut post_edit_ev = base_ev.clone();
    post_edit_ev["before_snapshot_id"] = serde_json::json!("nonexistent-before");
    let pe = eval(&post_edit_ev, &bp, &ap, &f_mod_p, &[]);
    assert_eq!(pe["freshness"], "stale", "{pe}");
    assert!(!pe["unknown_reasons"].as_array().unwrap().is_empty());

    // Worker root_id mismatch against target --root-id -> Unknown.
    let mut worker_ev = base_ev.clone();
    worker_ev["root_id"] = serde_json::json!("worker-worktree");
    assert_eq!(
        eval(&worker_ev, &bp, &ap, &fp, &["--root-id", "default"])["freshness"],
        "unknown"
    );

    // changed_during_scan on mapped path -> stale; non-mapped path -> unknown.
    let mut cds_snap = aj.clone();
    cds_snap["changed_during_scan"] = serde_json::json!(["a.txt"]);
    let cds_p = write_variant("after_cds", &cds_snap);
    let mut ev_map_a = base_ev.clone();
    ev_map_a["input_paths"] = serde_json::json!(["a.txt"]);
    assert_eq!(eval(&ev_map_a, &bp, &cds_p, &fp, &[])["freshness"], "stale");
    ev_map_a["input_paths"] = serde_json::json!(["b.txt"]);
    let cds_unrel = eval(&ev_map_a, &bp, &cds_p, &fp, &[]);
    assert_eq!(cds_unrel["freshness"], "unknown");
    assert!(!cds_unrel["unknown_reasons"].as_array().unwrap().is_empty());
}

// --- Bug counterexamples: fail on current implementation (see test.md). ---

#[test]
fn flow_snapshot_test_cli_relative_root_equals_and_cwd_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let proc_cwd = dir.path().join("proc");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&proc_cwd).unwrap();
    fs::create_dir_all(ws.join("dir=eq")).unwrap();
    fs::write(ws.join("dir=eq/f.txt"), "eq").unwrap();
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("sub/x.txt"), "sub").unwrap();

    // Control: absolute '=' path exists -> works.
    let eq_abs = ws.join("dir=eq");
    let r_abs = snap_cli_run_in(
        &proc_cwd,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            ws.to_str().unwrap(),
            "--root",
            eq_abs.to_str().unwrap(),
            "--json",
        ],
    );
    // Relative existing path containing '=' under --cwd.
    let r_eq = snap_cli_run_in(
        &proc_cwd,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            ws.to_str().unwrap(),
            "--root",
            "dir=eq",
            "--json",
        ],
    );
    // Relative plain path under --cwd.
    let r_sub = snap_cli_run_in(
        &proc_cwd,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            ws.to_str().unwrap(),
            "--root",
            "sub",
            "--json",
        ],
    );
    assert!(
        r_abs.status.success() && r_eq.status.success() && r_sub.status.success(),
        "expected all three to exit 0:\nabs exit={} out={}\nrel '=' exit={} out={}\nrel 'sub' exit={} out={}",
        r_abs.status,
        String::from_utf8_lossy(&r_abs.stdout),
        r_eq.status,
        String::from_utf8_lossy(&r_eq.stdout),
        r_sub.status,
        String::from_utf8_lossy(&r_sub.stdout),
    );
}

#[test]
fn flow_snapshot_test_cli_diff_partial_baseline_coverage_not_silent() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let r1 = dir.path().join("r1");
    let r2 = dir.path().join("r2");
    for p in [&ws, &r1, &r2] {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(r1.join("a.txt"), "1").unwrap();
    fs::write(r2.join("b.txt"), "1").unwrap();
    let s1 = format!("r1={}", r1.display());
    let s2 = format!("r2={}", r2.display());
    let b1 = snap_capture_saved(&ws, &s1, "baseline", "b1", "mb", &[]);
    let b2 = snap_capture_saved(&ws, &s2, "baseline", "b2", "mb", &[]);
    fs::write(r1.join("a.txt"), "2").unwrap();
    fs::write(r2.join("b.txt"), "2").unwrap();
    let t1 = snap_capture_saved(&ws, &s1, "integrated", "t1", "mb", &[]);
    let t2 = snap_capture_saved(&ws, &s2, "integrated", "t2", "mb", &[]);

    let from_p = dir.path().join("from_m.json");
    let to_p = dir.path().join("to_m.json");
    let base_partial_p = dir.path().join("base_only_r1.json");
    fs::write(
        &from_p,
        serde_json::json!({"snapshots": [b1, b2]}).to_string(),
    )
    .unwrap();
    fs::write(
        &to_p,
        serde_json::json!({"snapshots": [t1, t2]}).to_string(),
    )
    .unwrap();
    fs::write(
        &base_partial_p,
        serde_json::json!({"snapshots": [b1]}).to_string(),
    )
    .unwrap();

    let (v, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            from_p.to_str().unwrap(),
            "--to",
            to_p.to_str().unwrap(),
            "--baseline",
            base_partial_p.to_str().unwrap(),
            "--cwd",
            ws.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(
        v["completeness"], "partial",
        "baseline missing for root r2 must yield partial + diagnostic instead of empty net_changes and complete: {v}"
    );
    assert!(!v["diagnostics"].as_array().unwrap().is_empty(), "{v}");
}

#[test]
fn flow_snapshot_test_cli_status_multi_root_final_selected_per_root() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let r1 = dir.path().join("r1");
    let r2 = dir.path().join("r2");
    for p in [&ws, &r1, &r2] {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(r1.join("same1.txt"), "same").unwrap();
    fs::write(r2.join("same2.txt"), "same").unwrap();
    let s1 = format!("r1={}", r1.display());
    let s2 = format!("r2={}", r2.display());

    for (pt, st, en, tag) in [
        (
            "verify_before",
            "2026-12-23T10:00:00Z",
            "2026-12-23T10:00:01Z",
            "b",
        ),
        (
            "verify_after",
            "2026-12-23T10:00:05Z",
            "2026-12-23T10:00:06Z",
            "a",
        ),
        ("final", "2026-12-23T10:00:08Z", "2026-12-23T10:00:09Z", "f"),
    ] {
        let m1 = snap_capture_saved(&ws, &s1, pt, &format!("r1-{tag}"), "mrst", &[]);
        let m2 = snap_capture_saved(&ws, &s2, pt, &format!("r2-{tag}"), "mrst", &[]);
        for mut m in [m1, m2] {
            m["scan_started_at"] = serde_json::json!(st);
            m["scan_ended_at"] = serde_json::json!(en);
            let id = m["snapshot_id"].as_str().unwrap().to_string();
            fs::write(
                ws.join(format!(".preen/flow/runs/mrst/snapshots/{id}.json")),
                serde_json::to_string(&m).unwrap(),
            )
            .unwrap();
        }
    }
    let snap_at = |rid: &str, tag: &str| -> serde_json::Value {
        serde_json::from_str(
            &fs::read_to_string(
                ws.join(format!(".preen/flow/runs/mrst/snapshots/{rid}-{tag}.json")),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let evs = serde_json::json!([
        {"verification_id": "v-r1", "command_summary": "t", "exit_code": 0, "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z", "root_id": "r1", "scope_version": "v1", "before_snapshot_id": "r1-b", "after_snapshot_id": "r1-a"},
        {"verification_id": "v-r2", "command_summary": "t", "exit_code": 0, "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z", "root_id": "r2", "scope_version": "v1", "before_snapshot_id": "r2-b", "after_snapshot_id": "r2-a"}
    ]);
    let ef = dir.path().join("evs_mr.json");
    fs::write(&ef, evs.to_string()).unwrap();

    // Subcase A: --run-id only.
    let (va, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--run-id",
            "mrst",
            "--cwd",
            ws.to_str().unwrap(),
            "--evidence",
            ef.to_str().unwrap(),
            "--json",
        ],
    );
    // Subcase B: explicit --final multi-root JSON file.
    let finals_p = dir.path().join("finals_multi.json");
    fs::write(
        &finals_p,
        serde_json::json!({"snapshots": [snap_at("r1", "f"), snap_at("r2", "f")]}).to_string(),
    )
    .unwrap();
    let (vb, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--run-id",
            "mrst",
            "--cwd",
            ws.to_str().unwrap(),
            "--final",
            finals_p.to_str().unwrap(),
            "--evidence",
            ef.to_str().unwrap(),
            "--json",
        ],
    );
    let fa = &va["data"]["verifications"];
    let fb = &vb["data"]["verifications"];
    let ok_a = fa
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["freshness"] == "current");
    let ok_b = fb
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["freshness"] == "current");
    assert!(
        ok_a && ok_b,
        "both roots should be current per-root final selection:\n--run-id only: {va}\n--final multi: {vb}"
    );
}

#[test]
fn flow_snapshot_test_cli_status_live_inherits_scope_for_unchanged_tree() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "v1").unwrap();
    let w = ws.to_str().unwrap();

    for (pt, sid, st, en) in [
        (
            "verify_before",
            "lb",
            "2026-12-23T10:00:00Z",
            "2026-12-23T10:00:01Z",
        ),
        (
            "verify_after",
            "la",
            "2026-12-23T10:00:05Z",
            "2026-12-23T10:00:06Z",
        ),
    ] {
        let (v, _) = task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                pt,
                "--root",
                w,
                "--cwd",
                w,
                "--snapshot-id",
                sid,
                "--workspace-id",
                "ws-int",
                "--json",
            ],
        );
        let mut m = v["data"]["snapshot"].clone();
        m["scan_started_at"] = serde_json::json!(st);
        m["scan_ended_at"] = serde_json::json!(en);
        fs::write(
            dir.path().join(format!("{sid}.json")),
            serde_json::to_string(&m).unwrap(),
        )
        .unwrap();
    }

    let ev1 = serde_json::json!([{
        "verification_id": "v1", "command_summary": "t", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": "default", "workspace_id": "ws-int", "scope_version": "v1",
        "before_snapshot_id": "lb", "after_snapshot_id": "la"
    }]);
    let ef1 = dir.path().join("ev_live1.json");
    fs::write(&ef1, ev1.to_string()).unwrap();
    let before_tree = snapshot_tree(&ws.to_path_buf());
    let (v1, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--cwd",
            w,
            "--before",
            dir.path().join("lb.json").to_str().unwrap(),
            "--after",
            dir.path().join("la.json").to_str().unwrap(),
            "--evidence",
            ef1.to_str().unwrap(),
            "--live",
            "--json",
        ],
    );
    let after_tree = snapshot_tree(&ws.to_path_buf());
    assert_eq!(
        before_tree, after_tree,
        "--live must not write any file under workspace"
    );
    assert_eq!(
        v1["data"]["verifications"][0]["freshness"], "current",
        "unchanged content with workspace_id on evidence must stay current under --live without repeating --workspace-id: {v1}"
    );
}

#[test]
fn flow_snapshot_test_cli_status_rejects_unparsed_or_inverted_scan_timestamps() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "v1").unwrap();
    let w = ws.to_str().unwrap();

    let mut snaps = std::collections::BTreeMap::new();
    for (pt, sid, st, en) in [
        (
            "verify_before",
            "b",
            "2026-12-23T10:00:00Z",
            "2026-12-23T10:00:01Z",
        ),
        (
            "verify_after",
            "a",
            "2026-12-23T10:00:05Z",
            "2026-12-23T10:00:06Z",
        ),
        ("final", "f", "2026-12-23T10:00:08Z", "2026-12-23T10:00:09Z"),
    ] {
        let (v, _) = task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                pt,
                "--cwd",
                w,
                "--snapshot-id",
                sid,
                "--json",
            ],
        );
        let mut m = v["data"]["snapshot"].clone();
        m["scan_started_at"] = serde_json::json!(st);
        m["scan_ended_at"] = serde_json::json!(en);
        snaps.insert(sid.to_string(), m);
    }
    let ev = serde_json::json!([{
        "verification_id": "v", "command_summary": "t", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": "default", "scope_version": "v1",
        "before_snapshot_id": "b", "after_snapshot_id": "a"
    }]);
    let ef = dir.path().join("ev_ts.json");
    fs::write(&ef, ev.to_string()).unwrap();

    let cases = [
        (
            "before.scan_started_at unparseable",
            "b",
            "scan_started_at",
            "not-a-timestamp",
        ),
        (
            "before scan interval inverted (scan_started > scan_ended)",
            "b",
            "scan_started_at",
            "2026-12-23T10:00:01.500Z",
        ),
        (
            "after.scan_started_at unparseable",
            "a",
            "scan_started_at",
            "not-a-timestamp",
        ),
        (
            "final.scan_ended_at unparseable",
            "f",
            "scan_ended_at",
            "not-a-timestamp",
        ),
    ];
    let mut observed = Vec::new();
    let mut all_unknown = true;
    let bp = dir.path().join("base_b.json");
    let ap = dir.path().join("base_a.json");
    let fp = dir.path().join("base_f.json");
    fs::write(&bp, snaps["b"].to_string()).unwrap();
    fs::write(&ap, snaps["a"].to_string()).unwrap();
    fs::write(&fp, snaps["f"].to_string()).unwrap();
    for (idx, (label, sid, field, val)) in cases.iter().enumerate() {
        let mut m = snaps[*sid].clone();
        m[*field] = serde_json::json!(val);
        let p = dir.path().join(format!("case_{idx}.json"));
        fs::write(&p, serde_json::to_string(&m).unwrap()).unwrap();
        let ps = p.to_str().unwrap();
        let args = vec![
            "flow",
            "snapshot",
            "status",
            "--cwd",
            w,
            "--evidence",
            ef.to_str().unwrap(),
            "--before",
            if *sid == "b" {
                ps
            } else {
                bp.to_str().unwrap()
            },
            "--after",
            if *sid == "a" {
                ps
            } else {
                ap.to_str().unwrap()
            },
            "--final",
            if *sid == "f" {
                ps
            } else {
                fp.to_str().unwrap()
            },
            "--json",
        ];
        let (v, _) = task_ok_json(&ws, &args);
        let fr = v["data"]["verifications"][0]["freshness"]
            .as_str()
            .unwrap()
            .to_string();
        if fr != "unknown" {
            all_unknown = false;
        }
        observed.push(format!("{label} => freshness={fr}"));
    }
    assert!(
        all_unknown,
        "all invalid/inverted scan timestamps must yield unknown:\n{}",
        observed.join("\n")
    );
}

fn assert_no_dup_envelope_diags(v: &serde_json::Value) {
    let arr = v["diagnostics"].as_array().unwrap();
    let keys: Vec<String> = arr
        .iter()
        .map(|d| {
            format!(
                "{}|{}|{}",
                d["code"].as_str().unwrap_or(""),
                d["scope"].as_str().unwrap_or(""),
                d["message"].as_str().unwrap_or("")
            )
        })
        .collect();
    let uniq: BTreeSet<&String> = keys.iter().collect();
    assert_eq!(
        keys.len(),
        uniq.len(),
        "duplicate top-level diagnostics in {v}"
    );
}

#[test]
fn flow_snapshot_test_round2_g1_named_root_relative_value_against_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let proc_cwd = dir.path().join("proc");
    let ws = dir.path().join("ws");
    fs::create_dir_all(&proc_cwd).unwrap();
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::write(ws.join("sub/x.txt"), "sub").unwrap();
    let w = ws.to_str().unwrap();

    let r_rel = snap_cli_run_in(
        &proc_cwd,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--root",
            "myroot=sub",
            "--json",
        ],
    );
    assert!(
        r_rel.status.success(),
        "root_id=relpath failed: {}",
        String::from_utf8_lossy(&r_rel.stdout)
    );
    let v_rel: serde_json::Value = serde_json::from_slice(&r_rel.stdout).unwrap();
    assert_eq!(v_rel["data"]["snapshot"]["root_id"], "myroot");
    assert_eq!(
        v_rel["data"]["snapshot"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(v_rel["data"]["snapshot"]["entries"][0]["path"], "x.txt");

    let abs_spec = format!("absroot={}", ws.join("sub").display());
    let r_abs = snap_cli_run_in(
        &proc_cwd,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--root",
            abs_spec.as_str(),
            "--json",
        ],
    );
    assert!(
        r_abs.status.success(),
        "root_id=abspath failed: {}",
        String::from_utf8_lossy(&r_abs.stdout)
    );
    let v_abs: serde_json::Value = serde_json::from_slice(&r_abs.stdout).unwrap();
    assert_eq!(v_abs["data"]["snapshot"]["root_id"], "absroot");
    assert_eq!(v_abs["data"]["snapshot"]["entries"][0]["path"], "x.txt");
}

#[test]
fn flow_snapshot_test_round2_g2_missing_baseline_code_and_net_changes() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let r1 = dir.path().join("r1");
    let r2 = dir.path().join("r2");
    for p in [&ws, &r1, &r2] {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(r1.join("a.txt"), "1").unwrap();
    fs::write(r2.join("b.txt"), "1").unwrap();
    let s1 = format!("r1={}", r1.display());
    let s2 = format!("r2={}", r2.display());
    let b1 = snap_capture_saved(&ws, &s1, "baseline", "g2-b1", "g2mb", &[]);
    let b2 = snap_capture_saved(&ws, &s2, "baseline", "g2-b2", "g2mb", &[]);
    fs::write(r1.join("a.txt"), "2").unwrap();
    fs::write(r2.join("b.txt"), "2").unwrap();
    let t1 = snap_capture_saved(&ws, &s1, "integrated", "g2-t1", "g2mb", &[]);
    let t2 = snap_capture_saved(&ws, &s2, "integrated", "g2-t2", "g2mb", &[]);

    let from_p = dir.path().join("g2_from.json");
    let to_p = dir.path().join("g2_to.json");
    let base_p = dir.path().join("g2_base.json");
    fs::write(
        &from_p,
        serde_json::json!({"snapshots": [b1, b2]}).to_string(),
    )
    .unwrap();
    fs::write(
        &to_p,
        serde_json::json!({"snapshots": [t1, t2]}).to_string(),
    )
    .unwrap();
    fs::write(&base_p, serde_json::json!({"snapshots": [b1]}).to_string()).unwrap();

    let (v, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            from_p.to_str().unwrap(),
            "--to",
            to_p.to_str().unwrap(),
            "--baseline",
            base_p.to_str().unwrap(),
            "--cwd",
            ws.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(v["completeness"], "partial", "{v}");
    assert!(
        diag_codes(&v).contains(&"missing_baseline_root".to_string()),
        "missing missing_baseline_root code: {v}"
    );
    let diffs = v["data"]["diffs"].as_array().unwrap();
    let r1_diff = diffs
        .iter()
        .find(|d| d["root_id"] == "r1")
        .expect("r1 diff present");
    let nc = r1_diff["net_changes"].as_array().unwrap();
    assert!(
        nc.iter().any(|p| p == "a.txt"),
        "r1 net_changes must still be computed against its baseline: {r1_diff}"
    );
    assert_no_dup_envelope_diags(&v);
}

#[test]
fn flow_snapshot_test_round2_g3_remaining_timestamps_and_unique_diags() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "v1").unwrap();
    let w = ws.to_str().unwrap();

    let mut snaps = std::collections::BTreeMap::new();
    for (pt, sid, st, en) in [
        (
            "verify_before",
            "b",
            "2026-12-23T10:00:00Z",
            "2026-12-23T10:00:01Z",
        ),
        (
            "verify_after",
            "a",
            "2026-12-23T10:00:05Z",
            "2026-12-23T10:00:06Z",
        ),
        ("final", "f", "2026-12-23T10:00:08Z", "2026-12-23T10:00:09Z"),
    ] {
        let (v, _) = task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                pt,
                "--cwd",
                w,
                "--snapshot-id",
                sid,
                "--json",
            ],
        );
        let mut m = v["data"]["snapshot"].clone();
        m["scan_started_at"] = serde_json::json!(st);
        m["scan_ended_at"] = serde_json::json!(en);
        snaps.insert(sid.to_string(), m);
    }
    let ev = serde_json::json!([{
        "verification_id": "v", "command_summary": "t", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": "default", "scope_version": "v1",
        "before_snapshot_id": "b", "after_snapshot_id": "a"
    }]);
    let ef = dir.path().join("g3_ev.json");
    fs::write(&ef, ev.to_string()).unwrap();
    let bp = dir.path().join("g3_b.json");
    let ap = dir.path().join("g3_a.json");
    let fp = dir.path().join("g3_f.json");
    fs::write(&bp, snaps["b"].to_string()).unwrap();
    fs::write(&ap, snaps["a"].to_string()).unwrap();
    fs::write(&fp, snaps["f"].to_string()).unwrap();

    let cases = [
        ("a", "scan_ended_at", serde_json::json!("bad-ts")),
        (
            "a",
            "scan_ended_at",
            serde_json::json!("2026-12-23T10:00:04.500Z"),
        ), // after interval inverted (end < start)
        ("f", "scan_started_at", serde_json::json!("bad-ts")),
        (
            "f",
            "scan_ended_at",
            serde_json::json!("2026-12-23T10:00:07.500Z"),
        ), // final interval inverted (end < start)
    ];
    for (idx, (sid, field, val)) in cases.iter().enumerate() {
        let mut m = snaps[*sid].clone();
        m[*field] = val.clone();
        let p = dir.path().join(format!("g3_case_{idx}.json"));
        fs::write(&p, m.to_string()).unwrap();
        let ps = p.to_str().unwrap();
        let (v, _) = task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "status",
                "--cwd",
                w,
                "--evidence",
                ef.to_str().unwrap(),
                "--before",
                if *sid == "b" {
                    ps
                } else {
                    bp.to_str().unwrap()
                },
                "--after",
                if *sid == "a" {
                    ps
                } else {
                    ap.to_str().unwrap()
                },
                "--final",
                if *sid == "f" {
                    ps
                } else {
                    fp.to_str().unwrap()
                },
                "--json",
            ],
        );
        let rec = &v["data"]["verifications"][0];
        assert_eq!(
            rec["freshness"], "unknown",
            "case {idx} ({sid}.{field}={val}) must be unknown: {v}"
        );
        let urs = rec["unknown_reasons"].as_array().unwrap();
        let urs_str: Vec<&str> = urs.iter().filter_map(|x| x.as_str()).collect();
        let urs_set: BTreeSet<&&str> = urs_str.iter().collect();
        assert_eq!(
            urs_str.len(),
            urs_set.len(),
            "duplicate unknown_reasons: {rec}"
        );
        assert_no_dup_envelope_diags(&v);
    }
}

#[test]
fn flow_snapshot_test_round2_g4_rfc3339_offset_latest_final() {
    let (dir, ws, run_id, ef) = setup_g4_round2_fixture();

    // Timezone offset real-time ordering via --run-id (r1-f at 10:00:09Z must beat decoy at 02:00:20Z).
    let (va, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--run-id",
            run_id,
            "--cwd",
            ws.to_str().unwrap(),
            "--evidence",
            ef.to_str().unwrap(),
            "--json",
        ],
    );
    for v in va["data"]["verifications"].as_array().unwrap() {
        assert_eq!(
            v["freshness"], "current",
            "RFC3339 real-time latest final must be r1-f/r2-f, not decoy: {v}"
        );
    }
    drop(dir);
}

fn setup_g4_round2_fixture() -> (
    tempfile::TempDir,
    std::path::PathBuf,
    &'static str,
    std::path::PathBuf,
) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let r1 = dir.path().join("r1");
    let r2 = dir.path().join("r2");
    for p in [&ws, &r1, &r2] {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(r1.join("same1.txt"), "same").unwrap();
    fs::write(r2.join("same2.txt"), "same").unwrap();
    let s1 = format!("r1={}", r1.display());
    let s2 = format!("r2={}", r2.display());
    let run_id = "g4tz";

    for (pt, tag, st, en) in [
        (
            "baseline",
            "base",
            "2026-12-23T08:00:00Z",
            "2026-12-23T08:00:01Z",
        ),
        (
            "verify_before",
            "b",
            "2026-12-23T10:00:00Z",
            "2026-12-23T10:00:01Z",
        ),
        (
            "verify_after",
            "a",
            "2026-12-23T10:00:05Z",
            "2026-12-23T10:00:06Z",
        ),
        ("final", "f", "2026-12-23T10:00:08Z", "2026-12-23T10:00:09Z"),
    ] {
        for (rid, spec) in [("r1", &s1), ("r2", &s2)] {
            let mut m = snap_capture_saved(&ws, spec, pt, &format!("{rid}-{tag}"), run_id, &[]);
            m["scan_started_at"] = serde_json::json!(st);
            m["scan_ended_at"] = serde_json::json!(en);
            fs::write(
                ws.join(format!(
                    ".preen/flow/runs/{run_id}/snapshots/{}.json",
                    m["snapshot_id"].as_str().unwrap()
                )),
                m.to_string(),
            )
            .unwrap();
        }
    }

    // Decoy final for r1: lexically larger scan_ended_at but EARLIER real UTC instant, and modified content.
    // "2026-12-23T10:00:20+08:00" == 02:00:20Z (< 10:00:09Z real time), yet string > "2026-12-23T10:00:09Z".
    fs::write(r1.join("decoy.txt"), "decoy").unwrap();
    let mut decoy2 = snap_capture_saved(&ws, &s1, "final", "r1-f-decoy", run_id, &[]);
    fs::remove_file(r1.join("decoy.txt")).unwrap();
    decoy2["scan_started_at"] = serde_json::json!("2026-12-23T10:00:10+08:00");
    decoy2["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:20+08:00");
    fs::write(
        ws.join(format!(
            ".preen/flow/runs/{run_id}/snapshots/r1-f-decoy.json"
        )),
        decoy2.to_string(),
    )
    .unwrap();

    let evs = serde_json::json!([
        {"verification_id": "v-r1", "command_summary": "t", "exit_code": 0, "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z", "root_id": "r1", "scope_version": "v1", "before_snapshot_id": "r1-b", "after_snapshot_id": "r1-a"},
        {"verification_id": "v-r2", "command_summary": "t", "exit_code": 0, "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z", "root_id": "r2", "scope_version": "v1", "before_snapshot_id": "r2-b", "after_snapshot_id": "r2-a"}
    ]);
    let ef = dir.path().join("g4_evs.json");
    fs::write(&ef, evs.to_string()).unwrap();
    (dir, ws, run_id, ef)
}

#[test]
fn flow_snapshot_test_round2_g4_partial_explicit_final_per_root() {
    let (dir, ws, run_id, ef) = setup_g4_round2_fixture();
    let load_snap = |id: &str| -> serde_json::Value {
        serde_json::from_str(
            &fs::read_to_string(ws.join(format!(".preen/flow/runs/{run_id}/snapshots/{id}.json")))
                .unwrap(),
        )
        .unwrap()
    };

    // Explicit --final containing ONLY r1's final must not replace r2's final with r1's snapshot.
    let f_only_r1 = dir.path().join("g4_final_only_r1.json");
    fs::write(
        &f_only_r1,
        serde_json::json!({"snapshots": [load_snap("r1-f")]}).to_string(),
    )
    .unwrap();
    let (vb, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--run-id",
            run_id,
            "--cwd",
            ws.to_str().unwrap(),
            "--final",
            f_only_r1.to_str().unwrap(),
            "--evidence",
            ef.to_str().unwrap(),
            "--json",
        ],
    );
    let v_r2_b = vb["data"]["verifications"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["verification_id"] == "v-r2")
        .unwrap();
    assert_eq!(
        v_r2_b["freshness"], "current",
        "r2 must select its own root final (fallback to run snapshots), not cross-root r1 final: {vb}"
    );
    assert!(
        v_r2_b["changed_paths"].as_array().unwrap().is_empty(),
        "cross-root changed_paths on v-r2: {v_r2_b}"
    );
}

#[test]
fn flow_snapshot_test_round2_g5_live_scope_ws_cdiags_and_readonly() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "v1").unwrap();
    let w = ws.to_str().unwrap();

    for (pt, sid, st, en) in [
        (
            "verify_before",
            "lb5",
            "2026-12-23T10:00:00Z",
            "2026-12-23T10:00:01Z",
        ),
        (
            "verify_after",
            "la5",
            "2026-12-23T10:00:05Z",
            "2026-12-23T10:00:06Z",
        ),
    ] {
        let (v, _) = task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                pt,
                "--root",
                w,
                "--cwd",
                w,
                "--snapshot-id",
                sid,
                "--workspace-id",
                "ws-a",
                "--scope-version",
                "v2",
                "--json",
            ],
        );
        let mut m = v["data"]["snapshot"].clone();
        m["scan_started_at"] = serde_json::json!(st);
        m["scan_ended_at"] = serde_json::json!(en);
        fs::write(
            dir.path().join(format!("{sid}.json")),
            serde_json::to_string(&m).unwrap(),
        )
        .unwrap();
    }
    let ev1 = serde_json::json!([{
        "verification_id": "v1", "command_summary": "t", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": "default", "workspace_id": "ws-a", "scope_version": "v2",
        "before_snapshot_id": "lb5", "after_snapshot_id": "la5"
    }]);
    let ef = dir.path().join("g5_ev.json");
    fs::write(&ef, ev1.to_string()).unwrap();
    let lb5_p = dir.path().join("lb5.json");
    let la5_p = dir.path().join("la5.json");
    let base = [
        "flow",
        "snapshot",
        "status",
        "--cwd",
        w,
        "--before",
        lb5_p.to_str().unwrap(),
        "--after",
        la5_p.to_str().unwrap(),
        "--evidence",
        ef.to_str().unwrap(),
        "--live",
    ];

    let tree_before = snapshot_tree(&ws.to_path_buf());
    let mut args1 = base.to_vec();
    args1.push("--json");
    let (v1, _) = task_ok_json(&ws, &args1);
    assert_eq!(
        v1["data"]["verifications"][0]["freshness"], "current",
        "scope_version v2 + workspace ws-a must be inherited by --live: {v1}"
    );

    // Explicit --workspace-id must override inheritance and enforce cross-workspace isolation (not falsely current).
    let mut args2 = base.to_vec();
    args2.extend_from_slice(&["--workspace-id", "ws-other", "--json"]);
    let (v2, _) = task_ok_json(&ws, &args2);
    assert_eq!(
        v2["data"]["verifications"][0]["freshness"], "unknown",
        "explicit --workspace-id mismatch must yield unknown: {v2}"
    );

    // Live scan with budget gap -> cdiags must not be duplicated in envelope diagnostics.
    let mut args3 = base.to_vec();
    args3.extend_from_slice(&["--max-files", "0", "--json"]);
    let (v3, _) = task_ok_json(&ws, &args3);
    assert!(
        diag_codes(&v3).contains(&"budget_files_exceeded".to_string()),
        "expected budget_files_exceeded diag: {v3}"
    );
    assert_no_dup_envelope_diags(&v3);

    let tree_after = snapshot_tree(&ws.to_path_buf());
    assert_eq!(
        tree_before, tree_after,
        "--live must not write any files to workspace"
    );
}

#[test]
fn flow_snapshot_test_round2_ac01_missing_baseline_top_diag_and_complete() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "v1").unwrap();
    let w = ws.to_str().unwrap();

    let mut paths = Vec::new();
    for (pt, sid, st, en) in [
        (
            "verify_before",
            "acb",
            "2026-12-23T10:00:00Z",
            "2026-12-23T10:00:01Z",
        ),
        (
            "verify_after",
            "aca",
            "2026-12-23T10:00:05Z",
            "2026-12-23T10:00:06Z",
        ),
        (
            "final",
            "acf",
            "2026-12-23T10:00:08Z",
            "2026-12-23T10:00:09Z",
        ),
    ] {
        let (v, _) = task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "capture",
                "--point",
                pt,
                "--cwd",
                w,
                "--snapshot-id",
                sid,
                "--json",
            ],
        );
        let mut m = v["data"]["snapshot"].clone();
        m["scan_started_at"] = serde_json::json!(st);
        m["scan_ended_at"] = serde_json::json!(en);
        let p = dir.path().join(format!("{sid}.json"));
        fs::write(&p, serde_json::to_string(&m).unwrap()).unwrap();
        paths.push(p);
    }
    let ev = serde_json::json!([{
        "verification_id": "v", "command_summary": "t", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": "default", "scope_version": "v1",
        "before_snapshot_id": "acb", "after_snapshot_id": "aca"
    }]);
    let ef = dir.path().join("ac_ev.json");
    fs::write(&ef, ev.to_string()).unwrap();
    let (v, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--cwd",
            w,
            "--before",
            paths[0].to_str().unwrap(),
            "--after",
            paths[1].to_str().unwrap(),
            "--final",
            paths[2].to_str().unwrap(),
            "--evidence",
            ef.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(v["data"]["verifications"][0]["freshness"], "current", "{v}");
    assert_eq!(
        v["completeness"], "complete",
        "missing_baseline must not rewrite completeness to partial: {v}"
    );
    assert!(
        diag_codes(&v).contains(&"missing_baseline".to_string()),
        "eval_diags missing_baseline must propagate to top-level diagnostics: {v}"
    );
    assert_no_dup_envelope_diags(&v);
}

#[test]
fn flow_snapshot_test_r06_top_level_sensitive_keys_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let w = ws.to_str().unwrap();

    for extra in [
        serde_json::json!({"token": "x"}),
        serde_json::json!({"Raw_Output": "log"}),
        serde_json::json!({"ENV": {}}),
        serde_json::json!({"secret": "s"}),
    ] {
        let mut ev = serde_json::json!({
            "source_id": "s", "event_id": "bad-top", "kind": "verify.started", "payload": {}
        });
        for (k, v) in extra.as_object().unwrap() {
            ev[k] = v.clone();
        }
        let out = task_test_cli(
            &ws,
            &[
                "flow",
                "snapshot",
                "record",
                "--run-id",
                "rtop",
                "--cwd",
                w,
                "--event",
                &ev.to_string(),
                "--json",
            ],
        );
        assert!(
            !out.status.success(),
            "top-level sensitive key must be rejected: {ev}"
        );
    }
    let ev_dir = ws.join(".preen/flow/runs/rtop/events");
    let count = fs::read_dir(&ev_dir).map(|rd| rd.count()).unwrap_or(0);
    assert_eq!(count, 0, "rejected events must not write files");
}

#[test]
fn flow_snapshot_test_r01_manifest_ref_change_diff_and_status() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let w = ws.to_str().unwrap();

    let (a, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "verify_before",
            "--cwd",
            w,
            "--manifest-ref",
            "sha256:A",
            "--snapshot-id",
            "mra",
            "--json",
        ],
    );
    let (b, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "verify_after",
            "--cwd",
            w,
            "--manifest-ref",
            "sha256:B",
            "--snapshot-id",
            "mrb",
            "--json",
        ],
    );
    let pa = dir.path().join("mra.json");
    let pb = dir.path().join("mrb.json");
    let mut ma = a["data"]["snapshot"].clone();
    let mut mb = b["data"]["snapshot"].clone();
    ma["scan_started_at"] = serde_json::json!("2026-12-23T10:00:00Z");
    ma["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:01Z");
    mb["scan_started_at"] = serde_json::json!("2026-12-23T10:00:05Z");
    mb["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:06Z");
    fs::write(&pa, serde_json::to_string(&ma).unwrap()).unwrap();
    fs::write(&pb, serde_json::to_string(&mb).unwrap()).unwrap();

    let (d, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            pa.to_str().unwrap(),
            "--to",
            pb.to_str().unwrap(),
            "--cwd",
            w,
            "--json",
        ],
    );
    let diffs = if let Some(arr) = d["data"]["diffs"].as_array() {
        arr.clone()
    } else {
        vec![d["data"]["diff"].clone()]
    };
    let has_mr_mod = diffs.iter().any(|df| {
        df["modified"]
            .as_array()
            .map(|m| m.iter().any(|x| x["path"] == "<manifest_ref>"))
            .unwrap_or(false)
            || df["net_changes"]
                .as_array()
                .map(|n| n.contains(&serde_json::json!("<manifest_ref>")))
                .unwrap_or(false)
    });
    assert!(has_mr_mod, "diff must report manifest_ref change: {d}");

    let ev = serde_json::json!([{
        "verification_id": "vmr", "command_summary": "t", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": ma["root_id"].as_str().unwrap(), "scope_version": ma["scope_version"].as_str().unwrap(),
        "before_snapshot_id": "mra", "after_snapshot_id": "mrb"
    }]);
    let ef = dir.path().join("ev_mra.json");
    fs::write(&ef, ev.to_string()).unwrap();
    let (st, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--cwd",
            w,
            "--before",
            pa.to_str().unwrap(),
            "--after",
            pb.to_str().unwrap(),
            "--evidence",
            ef.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(
        st["data"]["verifications"][0]["freshness"], "stale",
        "manifest_ref change must make status stale: {st}"
    );
}

#[test]
fn flow_snapshot_test_r08_diff_isolates_workspace_and_root_kind() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "hello").unwrap();
    let w = ws.to_str().unwrap();

    let (cap, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            w,
            "--snapshot-id",
            "s1",
            "--json",
        ],
    );
    let mut from = cap["data"]["snapshot"].clone();
    from["root_kind"] = serde_json::json!("directory");
    from["workspace_id"] = serde_json::Value::Null;

    let mut to = from.clone();
    to["snapshot_id"] = serde_json::json!("s2");
    to["root_kind"] = serde_json::json!("git");
    to["workspace_id"] = serde_json::json!("other");
    to["entries"][0]["worktree_sha256"] =
        serde_json::json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");

    let pf = dir.path().join("from.json");
    let pt = dir.path().join("to.json");
    fs::write(&pf, from.to_string()).unwrap();
    fs::write(&pt, to.to_string()).unwrap();

    let (d, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            pf.to_str().unwrap(),
            "--to",
            pt.to_str().unwrap(),
            "--cwd",
            w,
            "--json",
        ],
    );
    assert_eq!(
        d["completeness"], "partial",
        "cross-scope diff must be partial: {d}"
    );
    assert!(
        diag_codes(&d).contains(&"incomparable_scope".to_string()),
        "must emit incomparable_scope: {d}"
    );
    let df = &d["data"]["diffs"][0];
    assert!(
        df["modified"].as_array().unwrap().is_empty(),
        "cross-scope diff must not report modified: {d}"
    );
    assert!(
        !df["incomparable"].as_array().unwrap().is_empty(),
        "cross-scope diff must populate incomparable: {d}"
    );

    // Same scope with mismatched baseline must also emit incomparable_scope and leave net_changes empty.
    let mut same_to = from.clone();
    same_to["snapshot_id"] = serde_json::json!("s3");
    same_to["entries"][0]["worktree_sha256"] =
        serde_json::json!("cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc");
    let pst = dir.path().join("same_to.json");
    fs::write(&pst, same_to.to_string()).unwrap();
    let (db, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "diff",
            "--from",
            pf.to_str().unwrap(),
            "--to",
            pst.to_str().unwrap(),
            "--baseline",
            pt.to_str().unwrap(),
            "--cwd",
            w,
            "--json",
        ],
    );
    assert_eq!(
        db["completeness"], "partial",
        "cross-scope baseline must be partial: {db}"
    );
    assert!(
        diag_codes(&db).contains(&"incomparable_scope".to_string()),
        "cross-scope baseline must emit incomparable_scope: {db}"
    );
    assert!(
        db["data"]["diffs"][0]["net_changes"]
            .as_array()
            .unwrap()
            .is_empty(),
        "cross-scope baseline must not compute net_changes: {db}"
    );
}

#[test]
fn flow_snapshot_test_r09_status_binds_explicit_before_after_per_root() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "ok").unwrap();
    let w = ws.to_str().unwrap();

    let (cap, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "verify_before",
            "--cwd",
            w,
            "--root",
            &format!("r1={w}"),
            "--snapshot-id",
            "eb",
            "--json",
        ],
    );
    let mut b = cap["data"]["snapshot"].clone();
    b["scan_started_at"] = serde_json::json!("2026-12-23T10:00:00Z");
    b["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:01Z");

    let mut a = b.clone();
    a["snapshot_id"] = serde_json::json!("ea");
    a["point"] = serde_json::json!("verify_after");
    a["scan_started_at"] = serde_json::json!("2026-12-23T10:00:05Z");
    a["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:06Z");

    let mut f = b.clone();
    f["snapshot_id"] = serde_json::json!("ef");
    f["point"] = serde_json::json!("final");
    f["scan_started_at"] = serde_json::json!("2026-12-23T10:00:07Z");
    f["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:08Z");

    let pb = dir.path().join("eb.json");
    let pa = dir.path().join("ea.json");
    let pf = dir.path().join("ef.json");
    fs::write(&pb, b.to_string()).unwrap();
    fs::write(&pa, a.to_string()).unwrap();
    fs::write(&pf, f.to_string()).unwrap();

    // Evidence omits before_snapshot_id and after_snapshot_id.
    let ev = serde_json::json!([
        {"verification_id": "v1", "command_summary": "t", "exit_code": 0, "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z", "root_id": "r1", "scope_version": "v1"},
        {"verification_id": "v2", "command_summary": "t", "exit_code": 0, "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z", "root_id": "r2", "scope_version": "v1"}
    ]);
    let evf = dir.path().join("ev_r09.json");
    fs::write(&evf, ev.to_string()).unwrap();

    let (st, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "status",
            "--cwd",
            w,
            "--before",
            pb.to_str().unwrap(),
            "--after",
            pa.to_str().unwrap(),
            "--final",
            pf.to_str().unwrap(),
            "--evidence",
            evf.to_str().unwrap(),
            "--json",
        ],
    );
    let vs = st["data"]["verifications"].as_array().unwrap();
    let v1 = vs.iter().find(|v| v["verification_id"] == "v1").unwrap();
    let v2 = vs.iter().find(|v| v["verification_id"] == "v2").unwrap();
    assert_eq!(v1["outcome"], "passed", "{st}");
    assert_eq!(
        v1["freshness"], "current",
        "explicit before/after must bind to r1: {st}"
    );
    assert_eq!(
        v2["freshness"], "unknown",
        "missing root r2 must stay unknown (no cross-root fallback): {st}"
    );
    assert!(
        diag_codes(&st).contains(&"missing_before_root".to_string()),
        "{st}"
    );
    assert!(
        diag_codes(&st).contains(&"missing_after_root".to_string()),
        "{st}"
    );
}

#[test]
fn flow_snapshot_test_r10_gaps_and_missing_hashes_block_current_and_stale() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("a.txt"), "aaa").unwrap();
    fs::write(ws.join("b.txt"), "bbb").unwrap();
    let w = ws.to_str().unwrap();

    let (cap, _) = task_ok_json(
        &ws,
        &[
            "flow",
            "snapshot",
            "capture",
            "--point",
            "verify_before",
            "--cwd",
            w,
            "--snapshot-id",
            "b0",
            "--json",
        ],
    );
    let mut b = cap["data"]["snapshot"].clone();
    b["scan_started_at"] = serde_json::json!("2026-12-23T10:00:00Z");
    b["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:01Z");

    let mut a = b.clone();
    a["snapshot_id"] = serde_json::json!("a0");
    a["point"] = serde_json::json!("verify_after");
    a["scan_started_at"] = serde_json::json!("2026-12-23T10:00:05Z");
    a["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:06Z");

    let mut f = b.clone();
    f["snapshot_id"] = serde_json::json!("f0");
    f["point"] = serde_json::json!("final");
    f["scan_started_at"] = serde_json::json!("2026-12-23T10:00:07Z");
    f["scan_ended_at"] = serde_json::json!("2026-12-23T10:00:08Z");

    let ev = serde_json::json!([{
        "verification_id": "v1", "command_summary": "t", "exit_code": 0,
        "started_at": "2026-12-23T10:00:02Z", "ended_at": "2026-12-23T10:00:04Z",
        "root_id": "default", "scope_version": "v1",
        "input_paths": ["a.txt"],
        "before_snapshot_id": "b0", "after_snapshot_id": "a0"
    }]);
    let evf = dir.path().join("ev_r10.json");
    fs::write(&evf, ev.to_string()).unwrap();

    let run_case = |name: &str,
                    bv: &serde_json::Value,
                    av: &serde_json::Value,
                    fv: &serde_json::Value|
     -> serde_json::Value {
        let pb = dir.path().join(format!("{name}_b.json"));
        let pa = dir.path().join(format!("{name}_a.json"));
        let pf = dir.path().join(format!("{name}_f.json"));
        fs::write(&pb, bv.to_string()).unwrap();
        fs::write(&pa, av.to_string()).unwrap();
        fs::write(&pf, fv.to_string()).unwrap();
        let (st, _) = task_ok_json(
            &ws,
            &[
                "flow",
                "snapshot",
                "status",
                "--cwd",
                w,
                "--before",
                pb.to_str().unwrap(),
                "--after",
                pa.to_str().unwrap(),
                "--final",
                pf.to_str().unwrap(),
                "--evidence",
                evf.to_str().unwrap(),
                "--json",
            ],
        );
        st
    };

    // Case 1: unrelated b.txt read_error gap in final must block current.
    let mut f_gap_b = f.clone();
    f_gap_b["gaps"] =
        serde_json::json!([{"code": "read_error", "path": "b.txt", "message": "denied"}]);
    let st1 = run_case("c1", &b, &a, &f_gap_b);
    assert_eq!(
        st1["completeness"], "partial",
        "unrelated gap must yield partial: {st1}"
    );
    assert_eq!(
        st1["data"]["verifications"][0]["freshness"], "unknown",
        "unrelated gap must block current: {st1}"
    );

    // Case 2: a.txt missing from after/final due to read_error gap must NOT fabricate deletion stale.
    let mut a_drop_a = a.clone();
    a_drop_a["entries"] = serde_json::json!(
        a["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["path"] != "a.txt")
            .cloned()
            .collect::<Vec<_>>()
    );
    a_drop_a["gaps"] =
        serde_json::json!([{"code": "read_error", "path": "a.txt", "message": "denied"}]);
    let mut f_drop_a = f.clone();
    f_drop_a["entries"] = a_drop_a["entries"].clone();
    f_drop_a["gaps"] = a_drop_a["gaps"].clone();
    let st2 = run_case("c2", &b, &a_drop_a, &f_drop_a);
    assert_eq!(
        st2["data"]["verifications"][0]["freshness"], "unknown",
        "read_error missing entry must not be stale: {st2}"
    );
    assert!(
        st2["data"]["verifications"][0]["stale_reasons"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{st2}"
    );
    assert!(
        st2["data"]["verifications"][0]["changed_paths"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{st2}"
    );

    // Case 3: all snapshots missing worktree_sha256 with empty gaps must block current.
    let strip_hash = |s: &serde_json::Value| -> serde_json::Value {
        let mut c = s.clone();
        for e in c["entries"].as_array_mut().unwrap() {
            e["worktree_sha256"] = serde_json::Value::Null;
        }
        c["gaps"] = serde_json::json!([]);
        c
    };
    let st3 = run_case("c3", &strip_hash(&b), &strip_hash(&a), &strip_hash(&f));
    assert_eq!(
        st3["completeness"], "partial",
        "missing hash must yield partial: {st3}"
    );
    assert_eq!(
        st3["data"]["verifications"][0]["freshness"], "unknown",
        "missing hash must block current: {st3}"
    );
}

#[cfg(unix)]
#[test]
fn flow_snapshot_test_r11_git_probe_failure_reports_gap_not_complete() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();

    // Fake git binary that always fails with exit 128.
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let fake_git = bin.join("git");
    fs::write(
        &fake_git,
        "#!/bin/sh\necho 'fatal: simulated failure' >&2\nexit 128\n",
    )
    .unwrap();
    let mut perms = fs::metadata(&fake_git).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_git, perms).unwrap();

    let home = dir.path().join("home");
    let cfg = dir.path().join("cfg");
    let data = dir.path().join("data");
    for d in [&home, &cfg, &data] {
        fs::create_dir_all(d).unwrap();
    }
    let old_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{old_path}", bin.display());

    let out = Command::new(env!("CARGO_BIN_EXE_preen"))
        .args([
            "flow",
            "snapshot",
            "capture",
            "--point",
            "baseline",
            "--cwd",
            repo.to_str().unwrap(),
            "--include",
            "Cargo.toml",
            "--json",
        ])
        .env("PATH", new_path)
        .env("PREEN_HOME_DIR", &home)
        .env("PREEN_CONFIG_DIR", &cfg)
        .env("PREEN_DATA_DIR", &data)
        .output()
        .expect("run preen");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let raw = String::from_utf8(out.stdout).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        v["completeness"], "partial",
        "git probe failure must not silently return complete: {v}"
    );
    assert!(
        v["data"]["snapshot"]["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["code"] == "git_command_error"),
        "must record git_command_error gap: {v}"
    );
    assert!(
        diag_codes(&v).contains(&"git_command_error".to_string()),
        "top-level diagnostics must include git_command_error: {v}"
    );
}

fn flow_context_write_def(dir: &std::path::Path, name: &str, def: serde_json::Value) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, serde_json::to_string_pretty(&def).unwrap()).unwrap();
    p
}

fn flow_context_split_def() -> serde_json::Value {
    serde_json::json!({
        "id": "ctx-split",
        "name": "Ctx Split",
        "description": "split prompt test flow",
        "host_protocol": "HOST_PROTOCOL_SECRET Sidecar {{slug}}",
        "stages": [
            {
                "id": "code",
                "title": "Code",
                "instruction": "LEGACY_MIXED_ROUTE {{task}}",
                "host_instruction": "Host-only guidance for {{task}}",
                "worker_instruction": "Worker implementation for {{task}}",
                "summary": "stage summary line",
                "outputs": ["out.md"],
                "transitions": [{"match_file": "out.md", "match_pattern": "OK", "goto": "verify"}],
                "next_stage": "verify"
            },
            {
                "id": "verify",
                "title": "Verify",
                "instruction": "OTHER_STAGE_HOST_SECRET",
                "worker_instruction": "OTHER_STAGE_WORKER_SECRET"
            }
        ]
    })
}

fn flow_context_ok(ws: &Path, extra: &[&str]) -> (serde_json::Value, String) {
    let mut args = vec!["flow", "context"];
    args.extend_from_slice(extra);
    args.push("--json");
    task_ok_json(ws, &args)
}

#[test]
fn flow_context_separates_host_and_worker_contexts() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "split.json", flow_context_split_def());
    let wfs = wf.to_str().unwrap();

    let (hv, hraw) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "host",
            "--task",
            "T",
            "--slug",
            "feat",
        ],
    );
    assert_eq!(
        hraw.matches("\"host_protocol\"").count(),
        1,
        "host_protocol key once: {hraw}"
    );
    assert!(
        hv["data"]["host_protocol"]
            .as_str()
            .unwrap()
            .contains("HOST_PROTOCOL_SECRET")
    );
    assert_eq!(hv["data"]["transitions"][0]["goto"], "verify");
    assert_eq!(hv["data"]["next_stage"], "verify");

    let (wv, wraw) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task",
            "T",
            "--slug",
            "feat",
        ],
    );
    assert_eq!(wv["schema_version"], "advisory-v1");
    for forbidden in [
        "host_protocol",
        "HOST_PROTOCOL_SECRET",
        "transitions",
        "next_stage",
        "verify",
        "OTHER_STAGE_HOST_SECRET",
        "OTHER_STAGE_WORKER_SECRET",
        "LEGACY_MIXED_ROUTE",
        "approved",
        "can_proceed",
    ] {
        assert!(
            !wraw.contains(forbidden),
            "worker output leaked `{forbidden}`: {wraw}"
        );
    }
}

#[test]
fn flow_context_legacy_definition_does_not_leak_mixed_instruction() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(
        dir.path(),
        "legacy.json",
        serde_json::json!({
            "id": "ctx-legacy",
            "name": "Legacy",
            "description": "legacy flow",
            "stages": [{"id": "code", "title": "Code", "instruction": "LEGACY_MIXED_BODY_9F {{task}}"}]
        }),
    );
    let wfs = wf.to_str().unwrap();
    let (hv, _) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "host",
        ],
    );
    assert_eq!(hv["data"]["legacy_definition"], true);
    assert!(
        hv["data"]["host_instruction"]
            .as_str()
            .unwrap()
            .contains("LEGACY_MIXED_BODY_9F")
    );

    let (wv, wraw) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
        ],
    );
    assert_eq!(wv["completeness"], "partial");
    assert!(diag_codes(&wv).contains(&"legacy_mixed_instruction".to_string()));
    assert_eq!(wv["data"]["worker_template"], "");
    assert!(
        !wraw.contains("LEGACY_MIXED_BODY_9F"),
        "legacy mixed body leaked: {wraw}"
    );
}

#[test]
fn flow_context_single_pass_interpolation_and_data_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let mut def = flow_context_split_def();
    def["stages"][0]["worker_instruction"] =
        serde_json::json!("Goal {{task}} | slug={{slug}} | unk={{unknown_x}}");
    let wf = flow_context_write_def(dir.path(), "interp.json", def);
    let wfs = wf.to_str().unwrap();
    let body = serde_json::json!({
        "task_brief": "Brief literal {{task}} and $(id)",
        "input_snippets": {"src/a.rs": "let v = \"{{task}} $(id)\";"},
        "acceptance_criteria": ["AC one"]
    })
    .to_string();
    let (v, _) = task_stdin_json(
        &ws,
        &[
            "flow",
            "context",
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task",
            "fix {{slug}}",
            "--slug",
            "my-slug",
            "--stdin",
            "--json",
        ],
        &body,
    );
    assert_eq!(
        v["data"]["worker_template"],
        "Goal fix {{slug}} | slug=my-slug | unk={{unknown_x}}"
    );
    let md = v["data"]["rendered_markdown"].as_str().unwrap();
    assert!(
        md.contains("Brief literal {{task}} and $(id)"),
        "brief expanded: {md}"
    );
    assert!(
        md.contains("let v = \"{{task}} $(id)\";"),
        "snippet expanded: {md}"
    );
    let missing: Vec<&str> = v["data"]["missing_variables"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        missing.contains(&"unknown_x"),
        "missing_variables: {missing:?}"
    );
    assert_eq!(v["completeness"], "partial");
}

#[test]
fn flow_context_depth_budget_and_cache_key() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "budget.json", flow_context_split_def());
    let wfs = wf.to_str().unwrap();
    let base = [
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--task-id",
        "T01",
        "--task",
        "fix",
    ];

    let (d, _) = flow_context_ok(&ws, &base);
    assert!(!d["data"]["depth_gaps"].as_array().unwrap().is_empty());

    let brief_file = dir.path().join("long-brief.txt");
    fs::write(&brief_file, "背".repeat(400)).unwrap();
    let bf = brief_file.to_str().unwrap();
    let (bud, _) = flow_context_ok(
        &ws,
        &[
            &base[..],
            &[
                "--brief-file",
                bf,
                "--max-input-tokens",
                "20",
                "--reserve-tokens",
                "5",
            ][..],
        ]
        .concat(),
    );
    assert_eq!(bud["data"]["budget_advice"]["over_budget"], true);
    assert_eq!(bud["data"]["budget_advice"]["suggest_split_task"], true);
    assert!(diag_codes(&bud).contains(&"context_over_budget".to_string()));

    let (pu, _) = flow_context_ok(&ws, &[&base[..], &["--planning-unknown"][..]].concat());
    assert!(diag_codes(&pu).contains(&"planning_capability_unknown".to_string()));
    assert!(pu["data"]["planning_capability_warning"].is_string());

    let k0 = d["data"]["cache_key"].as_str().unwrap();
    for extra in [
        &["--model", "model-b"][..],
        &["--depth", "brief"][..],
        &["--attempt", "2"][..],
    ] {
        let (kv, _) = flow_context_ok(&ws, &[&base[..], extra].concat());
        assert_ne!(kv["data"]["cache_key"].as_str().unwrap(), k0);
    }
}

#[test]
fn flow_context_export_preserves_manual_edits_and_attempts() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let art = dir.path().join("artifacts");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&art).unwrap();
    let wf = flow_context_write_def(dir.path(), "export.json", flow_context_split_def());
    let wfs = wf.to_str().unwrap();
    let arts = art.to_str().unwrap();
    let base = [
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--task-id",
        "T01",
        "--artifact-dir",
        arts,
        "--export",
    ];

    let (r1, _) = flow_context_ok(&ws, &base);
    assert_eq!(r1["data"]["export"]["status"], "written");
    let p1 = PathBuf::from(r1["data"]["export"]["path"].as_str().unwrap());
    assert!(p1.exists());

    let (r2, _) = flow_context_ok(&ws, &base);
    assert_eq!(r2["data"]["export"]["status"], "unchanged");

    fs::write(&p1, "manual human edit\n").unwrap();
    let (r3, _) = flow_context_ok(&ws, &base);
    assert_eq!(r3["data"]["export"]["status"], "manual_edit_preserved");
    assert!(
        r3["data"]["export"]["diff"]
            .as_str()
            .unwrap()
            .contains("manual human edit")
    );
    let alt = PathBuf::from(r3["data"]["export"]["alternate_path"].as_str().unwrap());
    assert!(alt.exists());
    assert_eq!(fs::read_to_string(&p1).unwrap(), "manual human edit\n");

    let (r4, _) = flow_context_ok(&ws, &[&base[..], &["--attempt", "2"][..]].concat());
    assert_eq!(r4["data"]["export"]["status"], "written");
    assert_ne!(r4["data"]["export"]["path"], r1["data"]["export"]["path"]);
    assert_eq!(fs::read_to_string(&p1).unwrap(), "manual human edit\n");
}

#[test]
fn flow_context_rejects_sensitive_json_and_symlink_export() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "sens.json", flow_context_split_def());
    let wfs = wf.to_str().unwrap();

    for body in [
        serde_json::json!({"api_key": "x"}).to_string(),
        serde_json::json!({"outer": {"token": "y"}}).to_string(),
        serde_json::json!({"env": {"A": "1"}}).to_string(),
    ] {
        let tag = ws.file_name().unwrap().to_str().unwrap();
        let base = dir.path().join(format!(".cli-env-{tag}"));
        let mut child = Command::new(env!("CARGO_BIN_EXE_preen"))
            .args([
                "flow",
                "context",
                "--workflow-file",
                wfs,
                "--stage",
                "code",
                "--audience",
                "worker",
                "--stdin",
                "--json",
            ])
            .env("PREEN_HOME_DIR", base.join("home"))
            .env("PREEN_CONFIG_DIR", base.join("cfg"))
            .env("PREEN_DATA_DIR", base.join("data"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            !out.status.success(),
            "sensitive JSON must be rejected: {body}"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let art = dir.path().join("art-sym");
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(&art).unwrap();
        symlink(outside.path(), art.join("workers")).unwrap();
        let out = task_test_cli(
            &ws,
            &[
                "flow",
                "context",
                "--workflow-file",
                wfs,
                "--stage",
                "code",
                "--audience",
                "worker",
                "--task-id",
                "T01",
                "--artifact-dir",
                art.to_str().unwrap(),
                "--export",
                "--json",
            ],
        );
        assert!(
            !out.status.success(),
            "symlinked workers dir must be rejected"
        );
        assert_eq!(
            fs::read_dir(outside.path()).unwrap().count(),
            0,
            "outside dir must stay empty"
        );
    }
}

#[test]
fn flow_context_edge_legacy_brief_and_single_pass_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let legacy_wf = flow_context_write_def(
        dir.path(),
        "legacy-brief.json",
        serde_json::json!({
            "id": "ctx-legacy-brief",
            "name": "LegacyBrief",
            "description": "legacy",
            "stages": [{"id": "code", "title": "Code", "instruction": "LEGACY_MIXED_SECRET_77 {{task}}"}]
        }),
    );
    let (wv, wraw) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            legacy_wf.to_str().unwrap(),
            "--stage",
            "code",
            "--audience",
            "worker",
            "--brief",
            "HOST_PROVIDED_BRIEF_88",
            "--task",
            "T",
        ],
    );
    assert_eq!(wv["data"]["legacy_definition"], true);
    assert_eq!(wv["data"]["worker_template"], "");
    assert_eq!(wv["completeness"], "partial");
    assert!(diag_codes(&wv).contains(&"legacy_mixed_instruction".to_string()));
    assert!(!wraw.contains("LEGACY_MIXED_SECRET_77"));
    assert!(wraw.contains("HOST_PROVIDED_BRIEF_88"));

    let mut split = flow_context_split_def();
    split["stages"][0]["worker_instruction"] =
        serde_json::json!("{{task}}|{{slug}}|{{feature_slug}}");
    let nest_wf = flow_context_write_def(dir.path(), "nest.json", split.clone());
    let (nv, _) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            nest_wf.to_str().unwrap(),
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task",
            "{{slug}}",
            "--slug",
            "{{task}}",
        ],
    );
    assert_eq!(nv["completeness"], "complete");
    assert_eq!(nv["data"]["worker_template"], "{{slug}}|{{task}}|{{task}}");
    assert_eq!(
        nv["data"]["worker_template"].as_str().unwrap(),
        "{{slug}}|{{task}}|{{task}}"
    );

    split["stages"][0]["worker_instruction"] =
        serde_json::json!("keep={{task}} unk={{foo}} open={{unclosed");
    let unclosed_wf = flow_context_write_def(dir.path(), "unclosed.json", split.clone());
    let (uv, _) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            unclosed_wf.to_str().unwrap(),
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task",
            "OK_TASK",
        ],
    );
    assert_eq!(uv["completeness"], "partial");
    assert_eq!(
        uv["data"]["worker_template"],
        "keep=OK_TASK unk={{foo}} open={{unclosed"
    );
    let missing: Vec<&str> = uv["data"]["missing_variables"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x.as_str())
        .collect();
    assert!(missing.contains(&"foo"), "missing={missing:?}");
    assert!(
        missing.contains(&"unclosed_placeholder"),
        "missing={missing:?}"
    );
    assert!(diag_codes(&uv).contains(&"missing_variable".to_string()));

    // Data blocks carry placeholders and shell syntax; must remain literal and never execute.
    let sentinel = dir.path().join("pwned-sentinel");
    let shell_payload = format!("$(touch {})", sentinel.display());
    let body = serde_json::json!({
        "task_brief": format!("brief {{{{task}}}} {{{{slug}}}} {shell_payload}"),
        "contract_refs": [format!("ref {{{{task}}}} {shell_payload}")],
        "input_snippets": {"k": format!("snip {{{{slug}}}} {shell_payload}")},
        "acceptance_criteria": [format!("ac {{{{task}}}} {shell_payload}")],
        "retry_reason": format!("retry {{{{slug}}}} {shell_payload}"),
        "previous_brief_ref": "refs/brief-0.md"
    });
    let body_path = dir.path().join("data-blocks.json");
    fs::write(&body_path, serde_json::to_string(&body).unwrap()).unwrap();
    let (dv, _) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            unclosed_wf.to_str().unwrap(),
            "--stage",
            "code",
            "--audience",
            "worker",
            "--input-json",
            body_path.to_str().unwrap(),
        ],
    );
    let md = dv["data"]["rendered_markdown"].as_str().unwrap();
    assert!(md.contains(&format!("brief {{{{task}}}} {{{{slug}}}} {shell_payload}")));
    assert!(md.contains(&format!("ref {{{{task}}}} {shell_payload}")));
    assert!(md.contains(&format!("snip {{{{slug}}}} {shell_payload}")));
    assert!(md.contains(&format!("ac {{{{task}}}} {shell_payload}")));
    assert!(md.contains(&format!("retry {{{{slug}}}} {shell_payload}")));
    assert!(
        !sentinel.exists(),
        "shell command in data block must never execute"
    );
}

#[test]
fn flow_context_edge_cache_key_all_dimensions_and_budget_core() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "cache.json", flow_context_split_def());
    let wfs = wf.to_str().unwrap();
    let base_args = vec![
        "--workflow-file".to_string(),
        wfs.to_string(),
        "--stage".to_string(),
        "code".to_string(),
        "--audience".to_string(),
        "worker".to_string(),
        "--task".to_string(),
        "t0".to_string(),
        "--slug".to_string(),
        "s0".to_string(),
        "--visit".to_string(),
        "1".to_string(),
        "--task-id".to_string(),
        "T01".to_string(),
        "--attempt".to_string(),
        "1".to_string(),
        "--model".to_string(),
        "m0".to_string(),
        "--depth".to_string(),
        "detailed".to_string(),
    ];
    let run_args = |args: &[String]| -> String {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        flow_context_ok(&ws, &refs).0["data"]["cache_key"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let k0 = run_args(&base_args);
    assert_eq!(
        k0,
        run_args(&base_args),
        "identical inputs must be idempotent"
    );

    for (flag, val) in [
        ("--visit", "2"),
        ("--model", "m1"),
        ("--depth", "brief"),
        ("--attempt", "2"),
        ("--task-id", "T02"),
        ("--task", "t1"),
        ("--slug", "s1"),
    ] {
        let mut args = base_args.clone();
        for i in 0..args.len().saturating_sub(1) {
            if args[i] == flag {
                args[i + 1] = val.to_string();
            }
        }
        assert_ne!(run_args(&args), k0, "changing {flag} must change cache_key");
    }

    let base_input = serde_json::json!({
        "task_brief": "brief v1",
        "contract_refs": ["c1"],
        "input_snippets": {"a.rs": "fn a() {}"},
        "allowed_write": ["src/a.rs"],
        "allowed_create": ["src/b.rs"],
        "forbidden_write": ["src/main.rs"],
        "acceptance_criteria": ["AC verify cargo test"],
        "retry_reason": "r1",
        "previous_brief_ref": "p1"
    });
    let run_input = |mut input: serde_json::Value, idx: usize| -> String {
        let p = dir.path().join(format!("ck-{idx}.json"));
        fs::write(&p, serde_json::to_string(&input).unwrap()).unwrap();
        input = serde_json::Value::Null;
        drop(input);
        let mut args = base_args.clone();
        args.push("--input-json".into());
        args.push(p.to_str().unwrap().to_string());
        run_args(&args)
    };
    let base_ck = run_input(base_input.clone(), 0);
    let replacements: Vec<(&str, serde_json::Value)> = vec![
        ("task_brief", serde_json::json!("brief v2")),
        ("contract_refs", serde_json::json!(["c2"])),
        ("input_snippets", serde_json::json!({"b.rs": "fn b() {}"})),
        ("allowed_write", serde_json::json!(["src/c.rs"])),
        ("allowed_create", serde_json::json!(["src/d.rs"])),
        ("forbidden_write", serde_json::json!(["src/lib.rs"])),
        ("acceptance_criteria", serde_json::json!(["AC other"])),
        ("retry_reason", serde_json::json!("r2")),
        ("previous_brief_ref", serde_json::json!("p2")),
    ];
    for (i, (key, val)) in replacements.into_iter().enumerate() {
        let mut changed = base_input.clone();
        changed[key] = val;
        assert_ne!(
            run_input(changed, i + 1),
            base_ck,
            "changing {key} must change cache_key"
        );
    }

    // Large non-core snippets push rendered text over budget while core stays small.
    let small_core = serde_json::json!({
        "task_brief": "fix bug",
        "acceptance_criteria": ["cargo test"],
        "input_snippets": {"big": "x".repeat(20000)}
    });
    let p1 = dir.path().join("bud-small-core.json");
    fs::write(&p1, serde_json::to_string(&small_core).unwrap()).unwrap();
    let (b1, _) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--input-json",
            p1.to_str().unwrap(),
            "--max-input-tokens",
            "100",
            "--reserve-tokens",
            "10",
        ],
    );
    let adv1 = &b1["data"]["budget_advice"];
    assert_eq!(adv1["over_budget"], true);
    assert_eq!(
        adv1["suggest_split_task"], false,
        "core fits budget: {adv1}"
    );
    assert_eq!(adv1["estimator"], "heuristic_chars_div_4");
    assert!(!adv1["trim_order"].as_array().unwrap().is_empty());
    assert!(diag_codes(&b1).contains(&"context_over_budget".to_string()));
}

#[test]
fn flow_context_edge_export_full_lifecycle_and_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let art = dir.path().join("art");
    fs::create_dir_all(&art).unwrap();
    let arts = art.to_str().unwrap();
    let mut def = flow_context_split_def();
    let wf_path = flow_context_write_def(dir.path(), "exp.json", def.clone());
    let wfs = wf_path.to_str().unwrap();

    let run_exp = |wfs_arg: &str, extra: &[&str]| {
        let mut args = vec![
            "flow",
            "context",
            "--workflow-file",
            wfs_arg,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task-id",
            "T01",
            "--artifact-dir",
            arts,
            "--export",
            "--json",
        ];
        args.extend_from_slice(extra);
        task_test_cli(&ws, &args)
    };
    let run_exp_ok = |wfs_arg: &str, extra: &[&str]| -> serde_json::Value {
        let out = run_exp(wfs_arg, extra);
        assert!(
            out.status.success(),
            "export failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let e1 = run_exp_ok(wfs, &[]);
    assert_eq!(e1["data"]["export"]["status"], "written");
    let p1 = PathBuf::from(e1["data"]["export"]["path"].as_str().unwrap());
    let first_disk = fs::read_to_string(&p1).unwrap();

    // Preen self-update: meta matches disk, new content differs -> updated + prompt.prev-*.
    def["stages"][0]["worker_instruction"] = serde_json::json!("Worker v2 updated body");
    fs::write(&wf_path, serde_json::to_string_pretty(&def).unwrap()).unwrap();
    let e2 = run_exp_ok(wfs, &[]);
    assert_eq!(e2["data"]["export"]["status"], "updated");
    assert_ne!(
        e2["data"]["export"]["previous_hash"],
        serde_json::Value::Null
    );
    let prev_path = PathBuf::from(e2["data"]["export"]["alternate_path"].as_str().unwrap());
    assert!(
        prev_path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("prompt.prev-")
    );
    assert_eq!(fs::read_to_string(&prev_path).unwrap(), first_disk);
    assert!(
        fs::read_to_string(&p1)
            .unwrap()
            .contains("Worker v2 updated body")
    );

    // Missing meta + differing content -> manual_edit_preserved, never overwrites.
    fs::remove_file(p1.parent().unwrap().join("prompt.meta.json")).unwrap();
    fs::write(&p1, "external no-meta content\n").unwrap();
    let e3 = run_exp_ok(wfs, &[]);
    assert_eq!(e3["data"]["export"]["status"], "manual_edit_preserved");
    assert!(
        e3["data"]["export"]["diff"]
            .as_str()
            .unwrap()
            .contains("external no-meta content")
    );
    let alt3 = PathBuf::from(e3["data"]["export"]["alternate_path"].as_str().unwrap());
    assert!(alt3.exists() && alt3 != p1);
    assert_eq!(
        fs::read_to_string(&p1).unwrap(),
        "external no-meta content\n"
    );

    // attempt=0 and bad task_id rejected, nothing written outside root.
    assert!(!run_exp(wfs, &["--attempt", "0"]).status.success());
    assert!(!run_exp(wfs, &["--task-id", ""]).status.success());
    assert!(!run_exp(wfs, &["--task-id", "../escape"]).status.success());
    assert!(!art.parent().unwrap().join("escape").exists());
}

#[cfg(unix)]
#[test]
fn flow_context_edge_export_symlink_rejections() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let art = dir.path().join("art");
    fs::create_dir_all(&art).unwrap();
    let arts = art.to_str().unwrap();
    let wf_path = flow_context_write_def(dir.path(), "exp-sym.json", flow_context_split_def());
    let wfs = wf_path.to_str().unwrap();
    let run_exp = |extra: &[&str]| {
        let mut args = vec![
            "flow",
            "context",
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task-id",
            "T01",
            "--artifact-dir",
            arts,
            "--export",
            "--json",
        ];
        args.extend_from_slice(extra);
        task_test_cli(&ws, &args)
    };

    // Symlinked prompt.meta.json and prompt.md and task dir rejected without touching targets.
    let outside_file = dir.path().join("outside-meta-target.json");
    fs::write(&outside_file, "{\"content_hash\":\"outside\"}").unwrap();
    let meta_dir = art.join("workers/T02/1");
    fs::create_dir_all(&meta_dir).unwrap();
    symlink(&outside_file, meta_dir.join("prompt.meta.json")).unwrap();
    let out_meta = run_exp(&["--task-id", "T02"]);
    assert!(!out_meta.status.success(), "meta symlink must be rejected");
    assert_eq!(
        fs::read_to_string(&outside_file).unwrap(),
        "{\"content_hash\":\"outside\"}"
    );
    assert!(!meta_dir.join("prompt.md").exists());

    let prompt_dir = art.join("workers/T03/1");
    fs::create_dir_all(&prompt_dir).unwrap();
    symlink(&outside_file, prompt_dir.join("prompt.md")).unwrap();
    assert!(!run_exp(&["--task-id", "T03"]).status.success());
    assert_eq!(
        fs::read_to_string(&outside_file).unwrap(),
        "{\"content_hash\":\"outside\"}"
    );

    let outside_dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(art.join("workers")).unwrap();
    symlink(outside_dir.path(), art.join("workers/T04")).unwrap();
    assert!(!run_exp(&["--task-id", "T04"]).status.success());
    assert_eq!(fs::read_dir(outside_dir.path()).unwrap().count(), 0);
}

#[test]
fn flow_context_edge_cli_flag_conflicts_and_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "cli.json", flow_context_split_def());
    let wfs = wf.to_str().unwrap();

    let must_fail = |extra: &[&str]| {
        let mut args = vec!["flow", "context"];
        args.extend_from_slice(extra);
        let out = task_test_cli(&ws, &args);
        assert!(!out.status.success(), "expected failure for {extra:?}");
    };

    must_fail(&[
        "--workflow",
        "x",
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "host",
    ]);
    must_fail(&["--stage", "code", "--audience", "host"]);
    must_fail(&[
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "host",
        "--export",
    ]);
    let brief_f = dir.path().join("b.txt");
    fs::write(&brief_f, "b").unwrap();
    must_fail(&[
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--brief",
        "x",
        "--brief-file",
        brief_f.to_str().unwrap(),
    ]);
    must_fail(&[
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--depth",
        "ultra",
    ]);

    let input_p = dir.path().join("in.json");
    fs::write(&input_p, "{\"task_brief\":\"x\"}").unwrap();
    must_fail(&[
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--input-json",
        input_p.to_str().unwrap(),
        "--stdin",
    ]);

    // Deeply nested sensitive key via --input-json must be rejected.
    let sens_p = dir.path().join("sens-deep.json");
    fs::write(&sens_p, r#"{"a":[{"b":{"c":{"api_key":"sk-secret"}}}]}"#).unwrap();
    must_fail(&[
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--input-json",
        sens_p.to_str().unwrap(),
    ]);

    // Legacy TOML file parses losslessly and new optional fields stay omitted when unset.
    let toml_wf = dir.path().join("legacy.toml");
    fs::write(
        &toml_wf,
        r#"id = "toml-legacy"
name = "TL"
description = "legacy toml"
[[stages]]
id = "code"
title = "Code"
instruction = "do {{task}}"
inputs = []
outputs = []
"#,
    )
    .unwrap();
    let (tv, traw) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            toml_wf.to_str().unwrap(),
            "--stage",
            "code",
            "--audience",
            "host",
            "--task",
            "Z",
        ],
    );
    assert_eq!(tv["schema_version"], "advisory-v1");
    assert_eq!(tv["data"]["legacy_definition"], true);
    assert_eq!(tv["data"]["host_instruction"], "do Z");
    assert!(!traw.contains("approved") && !traw.contains("can_proceed"));
}

#[test]
fn flow_context_edge_review_regressions() {
    use sha2::{Digest, Sha256};
    let hash8 = |s: &str| {
        let hex = format!("{:x}", Sha256::digest(s.as_bytes()));
        hex[..8].to_string()
    };

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let art = dir.path().join("art");
    fs::create_dir_all(&art).unwrap();
    let mut def = flow_context_split_def();
    let wf_path = flow_context_write_def(dir.path(), "review.json", def.clone());
    let wfs = wf_path.to_str().unwrap();
    let arts = art.to_str().unwrap();

    // R-04: --visit 0 and --attempt 0 fail at CLI boundary for all audiences without --export.
    for (aud, flag, msg) in [
        ("host", "--visit", "--visit 必须 >= 1"),
        ("worker", "--visit", "--visit 必须 >= 1"),
        ("worker", "--attempt", "--attempt 必须 >= 1"),
        ("host", "--attempt", "--attempt 必须 >= 1"),
    ] {
        let out = task_test_cli(
            &ws,
            &[
                "flow",
                "context",
                "--workflow-file",
                wfs,
                "--stage",
                "code",
                "--audience",
                aud,
                flag,
                "0",
            ],
        );
        assert!(!out.status.success(), "{aud} {flag} 0 must fail");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(msg),
            "unexpected stderr for {aud} {flag}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // R-05: oversized core constraints alone trigger suggest_split_task despite small goal/AC.
    for (field, val) in [
        ("forbidden_write", serde_json::json!(["x".repeat(4000)])),
        ("contract_refs", serde_json::json!(["c".repeat(4000)])),
    ] {
        let mut body = serde_json::json!({
            "task_brief": "fix bug",
            "acceptance_criteria": ["cargo test"],
            "max_input_tokens": 100,
            "reserve_tokens": 10,
        });
        body[field] = val;
        let input_p = dir.path().join(format!("review-budget-{field}.json"));
        fs::write(&input_p, serde_json::to_string(&body).unwrap()).unwrap();
        let (v, _) = flow_context_ok(
            &ws,
            &[
                "--workflow-file",
                wfs,
                "--stage",
                "code",
                "--audience",
                "worker",
                "--input-json",
                input_p.to_str().unwrap(),
            ],
        );
        let adv = &v["data"]["budget_advice"];
        assert_eq!(adv["over_budget"], true, "{field}: {adv}");
        assert_eq!(adv["suggest_split_task"], true, "{field}: {adv}");
    }

    // R-03: colliding prompt.prev-* and prompt.next-* with different content allocate -2.md.
    let base = [
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--task-id",
        "T01",
        "--artifact-dir",
        arts,
    ];
    let (r1, _) = flow_context_ok(&ws, &[&base[..], &["--export"][..]].concat());
    assert_eq!(r1["data"]["export"]["status"], "written");
    let p1 = PathBuf::from(r1["data"]["export"]["path"].as_str().unwrap());
    let old_content = fs::read_to_string(&p1).unwrap();
    let old_h8 = hash8(&old_content);

    def["stages"][0]["worker_instruction"] = serde_json::json!("Worker v2 review collision");
    fs::write(&wf_path, serde_json::to_string_pretty(&def).unwrap()).unwrap();
    let prev_base = p1
        .parent()
        .unwrap()
        .join(format!("prompt.prev-{old_h8}.md"));
    fs::write(&prev_base, "sentinel prev").unwrap();

    let (r2, _) = flow_context_ok(&ws, &[&base[..], &["--export"][..]].concat());
    assert_eq!(r2["data"]["export"]["status"], "updated");
    let prev2 = PathBuf::from(r2["data"]["export"]["alternate_path"].as_str().unwrap());
    assert_eq!(
        prev2.file_name().unwrap().to_str().unwrap(),
        format!("prompt.prev-{old_h8}-2.md")
    );
    assert_eq!(fs::read_to_string(&prev2).unwrap(), old_content);
    assert_eq!(fs::read_to_string(&prev_base).unwrap(), "sentinel prev");

    let expected_new_md = flow_context_ok(&ws, &base).0["data"]["rendered_markdown"]
        .as_str()
        .unwrap()
        .to_string();
    let new_h8 = hash8(&expected_new_md);
    fs::write(&p1, "manual edit on disk\n").unwrap();
    let next_base = p1
        .parent()
        .unwrap()
        .join(format!("prompt.next-{new_h8}.md"));
    fs::write(&next_base, "sentinel next").unwrap();

    let (r3, _) = flow_context_ok(&ws, &[&base[..], &["--export"][..]].concat());
    assert_eq!(r3["data"]["export"]["status"], "manual_edit_preserved");
    let next2 = PathBuf::from(r3["data"]["export"]["alternate_path"].as_str().unwrap());
    assert_eq!(
        next2.file_name().unwrap().to_str().unwrap(),
        format!("prompt.next-{new_h8}-2.md")
    );
    assert_eq!(fs::read_to_string(&next2).unwrap(), expected_new_md);
    assert_eq!(fs::read_to_string(&next_base).unwrap(), "sentinel next");
    assert_eq!(fs::read_to_string(&p1).unwrap(), "manual edit on disk\n");
}

#[cfg(unix)]
#[test]
fn flow_context_edge_review_version_symlink_rejections() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::symlink;
    let hash8 = |s: &str| {
        let hex = format!("{:x}", Sha256::digest(s.as_bytes()));
        hex[..8].to_string()
    };
    fn run_export(ws: &Path, wfs: &str, arts: &str, tid: &str) -> std::process::Output {
        task_test_cli(
            ws,
            &[
                "flow",
                "context",
                "--workflow-file",
                wfs,
                "--stage",
                "code",
                "--audience",
                "worker",
                "--task-id",
                tid,
                "--artifact-dir",
                arts,
                "--export",
                "--json",
            ],
        )
    }

    let dir = tempfile::tempdir().unwrap();
    let outside_root = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let art = dir.path().join("art");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&art).unwrap();
    let mut def = flow_context_split_def();
    let wf_path = flow_context_write_def(dir.path(), "review-sym.json", def.clone());
    let wfs = wf_path.to_str().unwrap();
    let arts = art.to_str().unwrap();
    let outside = outside_root.path().join("outside-target.txt");
    fs::write(&outside, "outside intact").unwrap();

    // prev-* symlink pointing outside artifact root fails without touching external target or prompt.
    let out1 = run_export(&ws, wfs, arts, "T01");
    assert!(out1.status.success(), "initial export failed");
    let e1: serde_json::Value = serde_json::from_slice(&out1.stdout).unwrap();
    let p1 = PathBuf::from(e1["data"]["export"]["path"].as_str().unwrap());
    let old_content = fs::read_to_string(&p1).unwrap();
    let old_h8 = hash8(&old_content);
    def["stages"][0]["worker_instruction"] = serde_json::json!("Worker v3 symlink collision");
    fs::write(&wf_path, serde_json::to_string_pretty(&def).unwrap()).unwrap();
    symlink(
        &outside,
        p1.parent()
            .unwrap()
            .join(format!("prompt.prev-{old_h8}.md")),
    )
    .unwrap();
    let out_prev = run_export(&ws, wfs, arts, "T01");
    assert!(!out_prev.status.success(), "prev symlink must be rejected");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside intact");
    assert_eq!(fs::read_to_string(&p1).unwrap(), old_content);

    // next-* symlink pointing outside artifact root fails without touching external target or manual edit.
    let out2 = run_export(&ws, wfs, arts, "T02");
    assert!(out2.status.success(), "second initial export failed");
    let e2: serde_json::Value = serde_json::from_slice(&out2.stdout).unwrap();
    let p2 = PathBuf::from(e2["data"]["export"]["path"].as_str().unwrap());
    fs::write(&p2, "manual change\n").unwrap();
    let (cur, _) = flow_context_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task-id",
            "T02",
        ],
    );
    let new_md = cur["data"]["rendered_markdown"].as_str().unwrap();
    let new_h8 = hash8(new_md);
    symlink(
        &outside,
        p2.parent()
            .unwrap()
            .join(format!("prompt.next-{new_h8}.md")),
    )
    .unwrap();
    let out_next = run_export(&ws, wfs, arts, "T02");
    assert!(!out_next.status.success(), "next symlink must be rejected");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "outside intact");
    assert_eq!(fs::read_to_string(&p2).unwrap(), "manual change\n");
}

#[test]
fn flow_context_edge_r2_same_content_reuse_and_concurrent_export() {
    use sha2::{Digest, Sha256};
    let sha256_hex = |s: &str| format!("{:x}", Sha256::digest(s.as_bytes()));

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let art = dir.path().join("art");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&art).unwrap();
    let arts = art.to_str().unwrap();
    let mut def = flow_context_split_def();
    let wf_path = flow_context_write_def(dir.path(), "reuse.json", def.clone());
    let wfs = wf_path.to_str().unwrap();
    let base = [
        "--workflow-file",
        wfs,
        "--stage",
        "code",
        "--audience",
        "worker",
        "--task-id",
        "T01",
        "--artifact-dir",
        arts,
    ];

    // R-03: pre-populated prompt.prev-<hash8>.md with identical content is reused (no -2.md).
    let (r1, _) = flow_context_ok(&ws, &[&base[..], &["--export"][..]].concat());
    assert_eq!(r1["data"]["export"]["status"], "written");
    let p1 = PathBuf::from(r1["data"]["export"]["path"].as_str().unwrap());
    let old_content = fs::read_to_string(&p1).unwrap();
    let old_h8 = &sha256_hex(&old_content)[..8];
    let prev_base = p1
        .parent()
        .unwrap()
        .join(format!("prompt.prev-{old_h8}.md"));
    fs::write(&prev_base, &old_content).unwrap();

    def["stages"][0]["worker_instruction"] = serde_json::json!("Worker v2 reuse body");
    fs::write(&wf_path, serde_json::to_string_pretty(&def).unwrap()).unwrap();
    let (r2, _) = flow_context_ok(&ws, &[&base[..], &["--export"][..]].concat());
    assert_eq!(r2["data"]["export"]["status"], "updated");
    assert_eq!(
        PathBuf::from(r2["data"]["export"]["alternate_path"].as_str().unwrap()),
        prev_base
    );
    assert!(
        !p1.parent()
            .unwrap()
            .join(format!("prompt.prev-{old_h8}-2.md"))
            .exists()
    );

    // R-03: pre-populated prompt.next-<hash8>.md with identical content is reused (no -2.md).
    let expected_new_md = flow_context_ok(&ws, &base).0["data"]["rendered_markdown"]
        .as_str()
        .unwrap()
        .to_string();
    let new_h8 = &sha256_hex(&expected_new_md)[..8];
    let next_base = p1
        .parent()
        .unwrap()
        .join(format!("prompt.next-{new_h8}.md"));
    fs::write(&next_base, &expected_new_md).unwrap();
    fs::write(&p1, "manual edit before reuse\n").unwrap();
    let (r3, _) = flow_context_ok(&ws, &[&base[..], &["--export"][..]].concat());
    assert_eq!(r3["data"]["export"]["status"], "manual_edit_preserved");
    assert_eq!(
        PathBuf::from(r3["data"]["export"]["alternate_path"].as_str().unwrap()),
        next_base
    );
    assert!(
        !p1.parent()
            .unwrap()
            .join(format!("prompt.next-{new_h8}-2.md"))
            .exists()
    );
    assert_eq!(
        fs::read_to_string(&p1).unwrap(),
        "manual edit before reuse\n"
    );

    // R-01: two concurrent CLI exports on the same task/attempt serialize cleanly with no data loss.
    let mut def_a = flow_context_split_def();
    def_a["stages"][0]["worker_instruction"] = serde_json::json!("CONCURRENT_BODY_A");
    let mut def_b = flow_context_split_def();
    def_b["stages"][0]["worker_instruction"] = serde_json::json!("CONCURRENT_BODY_B");
    let wf_a = flow_context_write_def(dir.path(), "conc-a.json", def_a);
    let wf_b = flow_context_write_def(dir.path(), "conc-b.json", def_b);
    let bin = env!("CARGO_BIN_EXE_preen");
    let spawn_export = |wf: PathBuf, tag: &str| {
        let base_env = dir.path().join(format!(".conc-env-{tag}"));
        std::process::Command::new(bin)
            .args([
                "flow",
                "context",
                "--workflow-file",
                wf.to_str().unwrap(),
                "--stage",
                "code",
                "--audience",
                "worker",
                "--task-id",
                "T_CONC",
                "--artifact-dir",
                arts,
                "--export",
                "--json",
            ])
            .env("PREEN_HOME_DIR", base_env.join("home"))
            .env("PREEN_CONFIG_DIR", base_env.join("cfg"))
            .env("PREEN_DATA_DIR", base_env.join("data"))
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let ca = spawn_export(wf_a, "a");
    let cb = spawn_export(wf_b, "b");
    let oa = ca.wait_with_output().unwrap();
    let ob = cb.wait_with_output().unwrap();
    assert!(
        oa.status.success(),
        "A failed: {}",
        String::from_utf8_lossy(&oa.stderr)
    );
    assert!(
        ob.status.success(),
        "B failed: {}",
        String::from_utf8_lossy(&ob.stderr)
    );
    let ja: serde_json::Value = serde_json::from_slice(&oa.stdout).unwrap();
    let jb: serde_json::Value = serde_json::from_slice(&ob.stdout).unwrap();
    let mut statuses = vec![
        ja["data"]["export"]["status"].as_str().unwrap().to_string(),
        jb["data"]["export"]["status"].as_str().unwrap().to_string(),
    ];
    statuses.sort();
    assert_eq!(
        statuses,
        vec!["updated", "written"],
        "unexpected statuses: {statuses:?}"
    );

    let conc_dir = art.join("workers/T_CONC/1");
    let final_md = fs::read_to_string(conc_dir.join("prompt.md")).unwrap();
    let final_meta: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(conc_dir.join("prompt.meta.json")).unwrap())
            .unwrap();
    assert_eq!(
        final_meta["content_hash"].as_str().unwrap(),
        sha256_hex(&final_md)
    );
    let prev_files: Vec<PathBuf> = fs::read_dir(&conc_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("prompt.prev-"))
        })
        .collect();
    assert_eq!(
        prev_files.len(),
        1,
        "expected exactly one prev copy: {prev_files:?}"
    );
    let prev_md = fs::read_to_string(&prev_files[0]).unwrap();
    let both = format!("{final_md}\n{prev_md}");
    assert!(both.contains("CONCURRENT_BODY_A") && both.contains("CONCURRENT_BODY_B"));
}

#[cfg(unix)]
#[test]
fn flow_context_edge_r2_hardlink_nlink_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let art = dir.path().join("art");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&art).unwrap();
    let arts = art.to_str().unwrap();
    let wf_path = flow_context_write_def(dir.path(), "hl.json", flow_context_split_def());
    let wfs = wf_path.to_str().unwrap();

    // Hard-linked prompt.md (nlink > 1) must be rejected without modifying either path.
    let p_dir = art.join("workers/T_HL1/1");
    fs::create_dir_all(&p_dir).unwrap();
    let prompt_alias = dir.path().join("alias-prompt.md");
    fs::write(&prompt_alias, "hardlink alias content").unwrap();
    fs::hard_link(&prompt_alias, p_dir.join("prompt.md")).unwrap();
    let out_p = task_test_cli(
        &ws,
        &[
            "flow",
            "context",
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task-id",
            "T_HL1",
            "--artifact-dir",
            arts,
            "--export",
            "--json",
        ],
    );
    assert!(
        !out_p.status.success(),
        "hardlinked prompt.md must be rejected"
    );
    let p_msg = format!(
        "{}{}",
        String::from_utf8_lossy(&out_p.stdout),
        String::from_utf8_lossy(&out_p.stderr)
    );
    assert!(p_msg.contains("硬链接"), "unexpected output: {p_msg}");
    assert_eq!(
        fs::read_to_string(&prompt_alias).unwrap(),
        "hardlink alias content"
    );
    assert!(!p_dir.join("prompt.meta.json").exists());

    // Hard-linked prompt.meta.json (nlink > 1) must also be rejected.
    let m_dir = art.join("workers/T_HL2/1");
    fs::create_dir_all(&m_dir).unwrap();
    let meta_alias = dir.path().join("alias-meta.json");
    fs::write(&meta_alias, "{\"content_hash\":\"alias\"}").unwrap();
    fs::hard_link(&meta_alias, m_dir.join("prompt.meta.json")).unwrap();
    let out_m = task_test_cli(
        &ws,
        &[
            "flow",
            "context",
            "--workflow-file",
            wfs,
            "--stage",
            "code",
            "--audience",
            "worker",
            "--task-id",
            "T_HL2",
            "--artifact-dir",
            arts,
            "--export",
            "--json",
        ],
    );
    assert!(
        !out_m.status.success(),
        "hardlinked prompt.meta.json must be rejected"
    );
    let m_msg = format!(
        "{}{}",
        String::from_utf8_lossy(&out_m.stdout),
        String::from_utf8_lossy(&out_m.stderr)
    );
    assert!(m_msg.contains("硬链接"), "unexpected output: {m_msg}");
    assert_eq!(
        fs::read_to_string(&meta_alias).unwrap(),
        "{\"content_hash\":\"alias\"}"
    );
    assert!(!m_dir.join("prompt.md").exists());
}

// ---------------------------------------------------------------------------
// flow compile 端到端测试
// ---------------------------------------------------------------------------

fn flow_compile_test_def(with_offline: bool) -> serde_json::Value {
    let mut def = serde_json::json!({
        "id": "fc-demo",
        "name": "Compile Demo",
        "description": "progressive compile test flow",
        "host_protocol": "HOST_PROTOCOL_ONLY Do not leak",
        "stages": [
            {
                "id": "code",
                "title": "编码",
                "instruction": "LEGACY_FULL_INSTRUCTION_BODY",
                "check_command": "test -f out.md",
                "host_instruction": "HOST_STAGE_GUIDANCE",
                "worker_instruction": "WORKER_STAGE_BODY",
                "summary": "编写实现并自检",
                "outputs": ["out.md"],
                "next_stage": "verify"
            },
            {
                "id": "verify",
                "title": "验证",
                "instruction": "OTHER_STAGE_INSTRUCTION",
                "worker_instruction": "OTHER_STAGE_WORKER",
                "summary": "运行验证"
            }
        ]
    });
    if with_offline {
        def["offline_summary"] = serde_json::json!("离线时按阶段摘要推进并保留验证");
        def["offline_constraints"] = serde_json::json!(["禁止循环调用 Preen"]);
    }
    def
}

fn flow_compile_ok(ws: &Path, extra: &[&str]) -> (serde_json::Value, String) {
    let mut args = vec!["flow", "compile"];
    args.extend_from_slice(extra);
    args.push("--json");
    task_ok_json(ws, &args)
}

fn flow_compile_diag_codes(v: &serde_json::Value) -> Vec<String> {
    v["diagnostics"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["code"].as_str().map(str::to_string))
        .collect()
}

fn flow_compile_find_mount<'a>(
    items: &'a [serde_json::Value],
    agent: &str,
) -> &'a serde_json::Value {
    items
        .iter()
        .find(|i| i["agent"].as_str() == Some(agent))
        .unwrap_or_else(|| panic!("mount item for {agent} missing in {items:?}"))
}

#[test]
fn flow_compile_l0_compact_modes_and_adapters() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "l0.json", flow_compile_test_def(true));
    let wfs = wf.to_str().unwrap();

    for agent in ["claude", "opencode", "gemini", "antigravity"] {
        let (v, raw) = flow_compile_ok(
            &ws,
            &[
                "--workflow-file",
                wfs,
                "--agent",
                agent,
                "--level",
                "compact",
            ],
        );
        assert_eq!(v["data"]["level"], "compact");
        let content = v["data"]["content"].as_str().unwrap();
        assert!(
            content.contains("离线"),
            "{agent} missing offline note: {content}"
        );
        assert!(
            content.contains("禁止循环调用 Preen"),
            "{agent} missing anti-loop note"
        );
        assert!(
            content.contains("definition_hash"),
            "{agent} missing definition_hash"
        );
        assert!(
            !content.contains("LEGACY_FULL_INSTRUCTION_BODY"),
            "leaked instruction: {content}"
        );
        assert!(
            !content.contains("check_command"),
            "leaked check_command: {content}"
        );
        assert!(
            !content.contains("OTHER_STAGE_INSTRUCTION"),
            "leaked other stage body"
        );
        assert!(v["data"]["summary"].is_null() && v["data"]["detail"].is_null());

        if agent == "gemini" {
            let parsed: toml::Value =
                toml::from_str(content).expect("gemini content must be valid TOML");
            let prompt = parsed.get("prompt").and_then(|p| p.as_str()).unwrap();
            assert!(prompt.contains("definition_hash"));
            assert!(
                !content.contains("'''"),
                "unexpected triple-quote escaping: {content}"
            );
            assert!(!raw.is_empty());
        }
        if agent == "antigravity" {
            assert!(!content.contains("disable-model-invocation"));
        }
    }

    let bare = flow_context_write_def(dir.path(), "l0-bare.json", flow_compile_test_def(false));
    let (v, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            bare.to_str().unwrap(),
            "--agent",
            "claude",
        ],
    );
    assert!(flow_compile_diag_codes(&v).contains(&"missing_safe_offline_summary".to_string()));
}

#[test]
fn flow_compile_l1_summary_dedup_and_l2_detail_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "l1.json", flow_compile_test_def(true));
    let wfs = wf.to_str().unwrap();

    let (s1, _) = flow_compile_ok(
        &ws,
        [
            "--workflow-file",
            wfs,
            "--agent",
            "claude",
            "--level",
            "summary",
            "--stage",
            "code",
            "--task",
            "实现特性",
            "--slug",
            "feat-a",
        ]
        .as_ref(),
    );
    let hash = s1["data"]["summary"]["context_hash"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!hash.is_empty());
    assert_eq!(s1["data"]["summary"]["unchanged"], false);
    assert!(!s1["data"]["content"].as_str().unwrap().is_empty());

    let (s2, _) = flow_compile_ok(
        &ws,
        [
            "--workflow-file",
            wfs,
            "--agent",
            "claude",
            "--level",
            "summary",
            "--stage",
            "code",
            "--task",
            "实现特性",
            "--slug",
            "feat-a",
            "--previous-hash",
            hash.as_str(),
        ]
        .as_ref(),
    );
    assert_eq!(s2["data"]["summary"]["unchanged"], true);
    assert_eq!(s2["data"]["content"].as_str().unwrap(), "");
    assert!(s2["data"]["summary"]["rendered_markdown"].is_null());

    let (d1, _) = flow_compile_ok(
        &ws,
        [
            "--workflow-file",
            wfs,
            "--agent",
            "claude",
            "--level",
            "detail",
            "--stage",
            "code",
            "--task-id",
            "T-42",
            "--attempt",
            "7",
        ]
        .as_ref(),
    );
    let task_ref = d1["data"]["detail"]["task_ref"].as_str().unwrap();
    assert!(
        task_ref.contains("T-42") && task_ref.contains("attempt-7"),
        "{task_ref}"
    );
    assert_eq!(d1["data"]["detail"]["supports_progressive_load"], true);

    let (d2, d2raw) = flow_compile_ok(
        &ws,
        [
            "--workflow-file",
            wfs,
            "--agent",
            "claude",
            "--level",
            "detail",
            "--stage",
            "code",
            "--task-id",
            "T-42",
            "--attempt",
            "7",
            "--no-progressive",
        ]
        .as_ref(),
    );
    assert_eq!(d2["data"]["detail"]["supports_progressive_load"], false);
    assert!(d2["data"]["detail"]["worker_context"].is_null());
    let local = d2["data"]["detail"]["inline_summary"].as_str().unwrap();
    assert!(!local.is_empty() && d2["data"]["content"].as_str().unwrap() == local);
    assert!(local.contains("编写实现并自检") || local.contains("WORKER_STAGE_BODY"));
    assert!(!d2raw.contains("HOST_PROTOCOL_ONLY"));
    assert!(!d2raw.contains("host_instruction"));
    assert!(!d2raw.contains("OTHER_STAGE_WORKER"));
}

#[test]
fn flow_compile_custom_file_path_and_zero_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let mut def = flow_compile_test_def(true);
    def["id"] = serde_json::json!("custom-demo");
    let wf = flow_context_write_def(dir.path(), "incoming.json", def);
    let wfs = wf.to_str().unwrap();

    let cfg_dir = dir.path().join(".cli-env-ws/cfg");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("preen.toml"),
        "[workflows.custom-demo]\nfile = \"renamed.toml\"\nagents = [\"claude-code\"]\n",
    )
    .unwrap();

    flow_compile_ok(&ws, &["--workflow-file", wfs, "--apply"]);
    let store_dir = dir.path().join(".cli-env-ws/home/.agents/workflows");
    assert!(
        store_dir.join("renamed.toml").is_file(),
        "renamed.toml 应已创建"
    );
    assert!(
        !store_dir.join("custom-demo.toml").exists(),
        "不应写入默认 custom-demo.toml"
    );

    flow_compile_ok(&ws, &["--workflow", "custom-demo"]);

    let skill_md = dir
        .path()
        .join(".cli-env-ws/home/.claude/skills/flow-custom-demo/SKILL.md");
    assert!(skill_md.is_file(), "apply 后 SKILL.md 应存在");
    let disable_out = task_test_cli(
        &ws,
        &[
            "flow",
            "disable",
            "custom-demo",
            "--agent",
            "claude-code",
            "--json",
        ],
    );
    assert!(
        disable_out.status.success(),
        "flow disable failed: {}",
        String::from_utf8_lossy(&disable_out.stderr)
    );
    assert!(
        !skill_md.exists(),
        "SKILL.md must be removed after flow disable"
    );

    let (v, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--tokenizer",
            "fixture",
            "--tokenizer-version",
            "1",
            "--token-count",
            "1",
            "--full-token-count",
            "0",
        ],
    );
    assert!(v["data"]["budget"]["reduction_pct"].is_null(), "{v}");
    assert!(
        v["data"]["budget"]["meets_reduction_target"].is_null(),
        "{v}"
    );
    let codes = flow_compile_diag_codes(&v);
    assert!(
        codes.contains(&"invalid_full_token_baseline".to_string()),
        "{codes:?}"
    );
    assert!(
        !codes.contains(&"l0_reduction_below_target".to_string()),
        "{codes:?}"
    );
}

#[test]
fn flow_compile_budget_honesty_without_and_with_tokenizer() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "b.json", flow_compile_test_def(true));
    let wfs = wf.to_str().unwrap();

    let (v0, _) = flow_compile_ok(&ws, &["--workflow-file", wfs, "--budget"]);
    assert!(v0["data"]["budget"]["token_count"].is_null());
    assert!(v0["data"]["budget"]["reduction_pct"].is_null());
    assert!(flow_compile_diag_codes(&v0).contains(&"tokenizer_unavailable".to_string()));

    let (v1, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--budget",
            "--tokenizer",
            "tiktoken",
            "--tokenizer-version",
            "1",
            "--token-count",
            "700",
            "--full-token-count",
            "1000",
        ],
    );
    assert_eq!(v1["data"]["budget"]["token_count"], 700);
    assert_eq!(v1["data"]["budget"]["full_token_count"], 1000);
    assert_eq!(v1["data"]["budget"]["within_token_budget"], false);
    assert_eq!(v1["data"]["budget"]["meets_reduction_target"], false);
    let codes = flow_compile_diag_codes(&v1);
    assert!(
        codes.contains(&"l0_budget_exceeded".to_string()),
        "{codes:?}"
    );
    assert!(
        codes.contains(&"l0_reduction_below_target".to_string()),
        "{codes:?}"
    );

    let partial = task_test_cli(
        &ws,
        &[
            "flow",
            "compile",
            "--workflow-file",
            wfs,
            "--tokenizer",
            "tiktoken",
            "--json",
        ],
    );
    assert!(
        !partial.status.success(),
        "partial tokenizer args must fail"
    );
}

#[test]
fn flow_compile_preview_apply_preserves_user_edits_and_fallback_full() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let mut def = flow_compile_test_def(true);
    let wf = flow_context_write_def(dir.path(), "m.json", def.clone());
    let wfs = wf.to_str().unwrap();

    let (applied, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--apply",
            "--level",
            "compact",
            "--agent",
            "claude,codex,opencode",
        ],
    );
    let applied_items = applied["data"].as_array().unwrap();
    let codex_target = PathBuf::from(
        flow_compile_find_mount(applied_items, "codex")["target_path"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(
        flow_compile_find_mount(applied_items, "codex")["action"],
        "create"
    );

    let (registered, _) = flow_compile_ok(&ws, &["--workflow", "fc-demo"]);
    assert_eq!(registered["data"]["level"], "compact");

    let claude_target = PathBuf::from(
        flow_compile_find_mount(applied_items, "claude-code")["target_path"]
            .as_str()
            .unwrap(),
    );
    let claude_before = fs::read_to_string(&claude_target).unwrap();

    let manual_marker = "\n<!-- MANUAL_USER_EDIT_KEEP_ME -->\n";
    let orig_codex = fs::read_to_string(&codex_target).unwrap();
    fs::write(&codex_target, format!("{orig_codex}{manual_marker}")).unwrap();

    def["description"] = serde_json::json!("progressive compile test flow REV2");
    flow_context_write_def(dir.path(), "m.json", def.clone());

    // 外部 workflow-file 直接 apply 改写后的内容必须因哈希冲突失败，不覆盖已登记定义
    let conflict_out = task_test_cli(
        &ws,
        &[
            "flow",
            "compile",
            "--workflow-file",
            wfs,
            "--apply",
            "--level",
            "compact",
            "--agent",
            "claude,codex,opencode",
            "--json",
        ],
    );
    assert!(
        !conflict_out.status.success(),
        "hash-conflicting external --apply must fail"
    );

    // flow set 指定未挂载的 gemini，避免默认 legacy full 自动刷新覆盖 compact 挂载与人工修改
    let rev2_raw = serde_json::to_string(&def).unwrap();
    let set_out = task_test_cli(
        &ws,
        &["flow", "set", "--data", &rev2_raw, "--agent", "gemini"],
    );
    assert!(
        set_out.status.success(),
        "flow set failed: {}",
        String::from_utf8_lossy(&set_out.stderr)
    );

    let (prev, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow",
            "fc-demo",
            "--preview",
            "--level",
            "compact",
            "--agent",
            "claude,codex,opencode",
        ],
    );
    let p_items = prev["data"].as_array().unwrap();
    assert_eq!(
        flow_compile_find_mount(p_items, "codex")["action"],
        "user_modified"
    );
    assert_eq!(
        flow_compile_find_mount(p_items, "claude-code")["action"],
        "update"
    );
    assert_eq!(
        flow_compile_find_mount(p_items, "opencode")["action"],
        "update"
    );

    let (app2, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow",
            "fc-demo",
            "--apply",
            "--level",
            "compact",
            "--agent",
            "claude,codex,opencode",
        ],
    );
    assert_eq!(
        flow_compile_find_mount(app2["data"].as_array().unwrap(), "codex")["action"],
        "user_modified"
    );
    let codex_after = fs::read_to_string(&codex_target).unwrap();
    assert!(codex_after.contains("MANUAL_USER_EDIT_KEEP_ME"));
    let claude_compact = fs::read_to_string(&claude_target).unwrap();
    assert_ne!(claude_compact, claude_before);
    assert!(claude_compact.contains("definition_hash"));

    let (fb, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow",
            "fc-demo",
            "--apply",
            "--fallback-full",
            "--agent",
            "opencode",
        ],
    );
    let fb_items = fb["data"].as_array().unwrap();
    assert_eq!(
        fb_items.len(),
        1,
        "fallback-full must only touch opencode: {fb_items:?}"
    );
    assert_eq!(
        flow_compile_find_mount(fb_items, "opencode")["compile_mode"],
        "full"
    );
    assert_eq!(fs::read_to_string(&claude_target).unwrap(), claude_compact);
    assert!(
        fs::read_to_string(&codex_target)
            .unwrap()
            .contains("MANUAL_USER_EDIT_KEEP_ME")
    );

    // 未传 --level 且未传 --fallback-full 的 --apply 必须保留 opencode 已有的 full 模式
    let (keep_fb, _) = flow_compile_ok(
        &ws,
        &["--workflow", "fc-demo", "--apply", "--agent", "opencode"],
    );
    let keep_item = flow_compile_find_mount(keep_fb["data"].as_array().unwrap(), "opencode");
    assert_eq!(
        keep_item["compile_mode"], "full",
        "opencode mode must stay full: {keep_item}"
    );
    assert_eq!(
        keep_item["action"], "up_to_date",
        "opencode mount must be up_to_date: {keep_item}"
    );
}

#[test]
fn flow_compile_rejects_runtime_mount_levels_and_supports_external_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    // 1. --preview / --apply 拒绝 L1/L2，单次渲染 detail/summary 仍可用且不写 flow-*.toml
    let mut level_def = flow_compile_test_def(true);
    level_def["id"] = serde_json::json!("fc-levels");
    level_def["stages"][1]["id"] = serde_json::json!("second");
    level_def["stages"][0]["next_stage"] = serde_json::json!("second");
    level_def["stages"][1]["worker_instruction"] = serde_json::json!("SECOND_STAGE_WORKER_BODY");
    let level_wf = flow_context_write_def(dir.path(), "levels.json", level_def);
    let level_wfs = level_wf.to_str().unwrap();

    for extra in [
        vec!["--level", "detail", "--stage", "second", "--apply"],
        vec!["--level", "detail", "--stage", "second", "--preview"],
        vec!["--level", "summary", "--stage", "second", "--apply"],
        vec!["--level", "summary", "--preview"],
    ] {
        let mut args = vec![
            "flow",
            "compile",
            "--workflow-file",
            level_wfs,
            "--agent",
            "gemini",
        ];
        args.extend(extra);
        args.push("--json");
        let out = task_test_cli(&ws, &args);
        assert!(
            !out.status.success(),
            "runtime level mount args {:?} must fail",
            args
        );
    }

    let (single, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            level_wfs,
            "--agent",
            "gemini",
            "--level",
            "detail",
            "--stage",
            "second",
        ],
    );
    let content = single["data"]["content"].as_str().unwrap();
    assert!(
        content.contains("SECOND_STAGE_WORKER_BODY"),
        "detail missing second stage: {content}"
    );
    assert!(
        !content.contains("WORKER_STAGE_BODY"),
        "detail leaked other stage: {content}"
    );

    let mut flow_tomls = Vec::new();
    let mut stack = vec![dir.path().to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in fs::read_dir(&cur).into_iter().flatten().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.starts_with("flow-") && n.ends_with(".toml"))
            {
                flow_tomls.push(p);
            }
        }
    }
    assert!(
        flow_tomls.is_empty(),
        "unexpected flow-*.toml written: {flow_tomls:?}"
    );

    // 2. 空工作流库外部定义 --apply 落盘 TOML 后可直接 --workflow 查询并 disable 卸载
    let mut ext_def = flow_compile_test_def(true);
    ext_def["id"] = serde_json::json!("ext-lifecycle");
    let ext_wf = flow_context_write_def(dir.path(), "ext.json", ext_def);
    let ext_wfs = ext_wf.to_str().unwrap();

    flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            ext_wfs,
            "--agent",
            "claude",
            "--apply",
            "--fallback-full",
        ],
    );
    let skill_md = dir
        .path()
        .join(".cli-env-ws/home/.claude/skills/flow-ext-lifecycle/SKILL.md");
    assert!(
        skill_md.exists(),
        "SKILL.md must exist after external apply"
    );

    flow_compile_ok(&ws, &["--workflow", "ext-lifecycle"]);
    let disable_out = task_test_cli(
        &ws,
        &[
            "flow",
            "disable",
            "ext-lifecycle",
            "--agent",
            "claude",
            "--json",
        ],
    );
    assert!(
        disable_out.status.success(),
        "flow disable failed: {}",
        String::from_utf8_lossy(&disable_out.stderr)
    );
    assert!(
        !skill_md.exists(),
        "SKILL.md must be removed after flow disable"
    );

    // 3. 负缩减率不被吞为 0
    let (neg, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            ext_wfs,
            "--budget",
            "--tokenizer",
            "tk",
            "--tokenizer-version",
            "1",
            "--token-count",
            "700",
            "--full-token-count",
            "350",
        ],
    );
    assert_eq!(
        neg["data"]["budget"]["reduction_pct"].as_f64(),
        Some(-100.0)
    );

    // 4. --preview 对缺失离线摘要定义批次内只报 1 次 missing_safe_offline_summary
    let bare_wf = flow_context_write_def(
        dir.path(),
        "bare-preview.json",
        flow_compile_test_def(false),
    );
    let (pv, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            bare_wf.to_str().unwrap(),
            "--preview",
            "--agent",
            "claude,codex,gemini",
            "--level",
            "compact",
        ],
    );
    let count = flow_compile_diag_codes(&pv)
        .iter()
        .filter(|c| c.as_str() == "missing_safe_offline_summary")
        .count();
    assert_eq!(
        count, 1,
        "missing_safe_offline_summary must be deduplicated: {pv}"
    );
}

#[test]
fn flow_compile_apply_preserves_unmanaged_file_and_registry() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "unmanaged.json", flow_compile_test_def(true));
    let wfs = wf.to_str().unwrap();

    let claude_target = dir
        .path()
        .join(".cli-env-ws/home/.claude/skills/flow-fc-demo/SKILL.md");
    fs::create_dir_all(claude_target.parent().unwrap()).unwrap();
    let sentinel = "USER_UNMANAGED_CONTENT_KEEP_UNTOUCHED";
    fs::write(&claude_target, sentinel).unwrap();

    let (applied, _) = flow_compile_ok(
        &ws,
        &["--workflow-file", wfs, "--apply", "--agent", "claude"],
    );
    let item = flow_compile_find_mount(applied["data"].as_array().unwrap(), "claude-code");
    assert_eq!(item["action"], "unmanaged", "unmanaged item: {item}");
    assert_eq!(fs::read_to_string(&claude_target).unwrap(), sentinel);

    let preen_toml = dir.path().join(".cli-env-ws/cfg/preen.toml");
    if preen_toml.exists() {
        let raw = fs::read_to_string(&preen_toml).unwrap();
        let val: toml::Value = toml::from_str(&raw).unwrap();
        if let Some(wf_entry) = val.get("workflows").and_then(|w| w.get("fc-demo")) {
            if let Some(agents) = wf_entry.get("agents").and_then(|a| a.as_array()) {
                assert!(
                    !agents.iter().any(|a| a.as_str() == Some("claude-code")),
                    "{raw}"
                );
            }
            if let Some(modes) = wf_entry
                .get("agent_compile_modes")
                .and_then(|m| m.as_table())
            {
                assert!(!modes.contains_key("claude-code"), "{raw}");
            }
        }
    }
}

#[test]
fn flow_compile_corrupt_toml_compact_placeholders_and_default_agents() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let home = dir.path().join(".cli-env-ws/home");

    // 1. 已存在损坏 TOML 时外部 --apply 失败且原文件逐字节保留、目标挂载不创建
    let corrupt_dir = home.join(".agents/workflows");
    fs::create_dir_all(&corrupt_dir).unwrap();
    let corrupt_path = corrupt_dir.join("corrupt-wf.toml");
    let corrupt_bytes = b"not valid toml [[[\n";
    fs::write(&corrupt_path, corrupt_bytes).unwrap();

    let mut cdef = flow_compile_test_def(true);
    cdef["id"] = serde_json::json!("corrupt-wf");
    let cwf = flow_context_write_def(dir.path(), "ext_corrupt_wf.json", cdef);
    let out = task_test_cli(
        &ws,
        &[
            "flow",
            "compile",
            "--workflow-file",
            cwf.to_str().unwrap(),
            "--agent",
            "claude",
            "--apply",
            "--json",
        ],
    );
    assert!(
        !out.status.success(),
        "corrupt existing TOML must fail --apply"
    );
    assert_eq!(fs::read(&corrupt_path).unwrap(), corrupt_bytes);
    assert!(
        !home
            .join(".claude/skills/flow-corrupt-wf/SKILL.md")
            .exists(),
        "claude target must not be created on failed apply"
    );

    // 2. compact Markdown 各客户端任务占位符
    let wf = flow_context_write_def(dir.path(), "ph.json", flow_compile_test_def(true));
    let wfs = wf.to_str().unwrap();
    for (agent, token) in [
        ("claude", "<task>"),
        ("omp", "$ARGUMENTS"),
        ("cline", "<user-task>"),
        ("windsurf", "<user-task>"),
        ("gemini", "{{args}}"),
    ] {
        let (v, _) = flow_compile_ok(
            &ws,
            &[
                "--workflow-file",
                wfs,
                "--agent",
                agent,
                "--level",
                "compact",
            ],
        );
        let content = v["data"]["content"].as_str().unwrap();
        assert!(
            content.contains(token),
            "{agent} compact missing `{token}`: {content}"
        );
    }

    // 3. 按 ID --apply 不传 --agent 时锁内读取默认已启用客户端
    flow_compile_ok(
        &ws,
        &["--workflow-file", wfs, "--agent", "claude,codex", "--apply"],
    );
    let (by_id, _) = flow_compile_ok(&ws, &["--workflow", "fc-demo", "--apply"]);
    let items = by_id["data"].as_array().unwrap();
    assert_eq!(
        items.len(),
        2,
        "default agents from locked config: {items:?}"
    );
    assert!(flow_compile_find_mount(items, "claude-code")["target_path"].is_string());
    assert!(flow_compile_find_mount(items, "codex")["target_path"].is_string());
}

#[cfg(unix)]
#[test]
fn flow_compile_apply_rejects_dot_trae_ancestor_symlink_without_blocking_claude() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "trae-sym.json", flow_compile_test_def(true));
    let wfs = wf.to_str().unwrap();

    let home = dir.path().join(".cli-env-ws/home");
    fs::create_dir_all(&home).unwrap();
    let outside = dir.path().join("trae-outside");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, home.join(".trae")).unwrap();

    let (applied, _) = flow_compile_ok(
        &ws,
        &["--workflow-file", wfs, "--apply", "--agent", "trae,claude"],
    );
    let items = applied["data"].as_array().unwrap();
    assert_eq!(flow_compile_find_mount(items, "trae")["action"], "error");
    assert_eq!(
        flow_compile_find_mount(items, "claude-code")["action"],
        "create"
    );
    assert!(
        fs::read_dir(&outside).unwrap().next().is_none(),
        "outside must remain empty"
    );

    let preen_toml = dir.path().join(".cli-env-ws/cfg/preen.toml");
    let raw = fs::read_to_string(&preen_toml).unwrap();
    let val: toml::Value = toml::from_str(&raw).unwrap();
    let wf_entry = &val["workflows"]["fc-demo"];
    if let Some(agents) = wf_entry.get("agents").and_then(|a| a.as_array()) {
        assert!(!agents.iter().any(|a| a.as_str() == Some("trae")), "{raw}");
    }
    if let Some(modes) = wf_entry
        .get("agent_compile_modes")
        .and_then(|m| m.as_table())
    {
        assert!(!modes.contains_key("trae"), "{raw}");
    }
}

#[test]
fn flow_compile_worker_profiles_gemini_triple_quotes_and_invalid_level() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();

    for (id, chain) in [
        ("worker-lite", "guide → execute → check"),
        (
            "worker-std",
            "route → design → implement → test → review → accept",
        ),
        (
            "worker-spec",
            "triage → plan → implement → test → review → finish",
        ),
    ] {
        let mut def = flow_compile_test_def(true);
        def["id"] = serde_json::json!(id);
        let wf = flow_context_write_def(dir.path(), &format!("{id}.json"), def);
        let (v, _) = flow_compile_ok(&ws, &["--workflow-file", wf.to_str().unwrap()]);
        assert_eq!(
            v["data"]["level"], "compact",
            "{id} must default to compact"
        );
        assert!(
            v["data"]["content"].as_str().unwrap().contains(chain),
            "{id} missing chain `{chain}`"
        );
        assert_eq!(
            v["data"]["content"]
                .as_str()
                .unwrap()
                .contains("不得跳过终验门禁"),
            id == "worker-lite"
        );
    }

    let mut qdef = flow_compile_test_def(true);
    qdef["description"] = serde_json::json!("desc ''' untouched");
    let qwf = flow_context_write_def(dir.path(), "quotes.json", qdef);
    for extra in [vec![], vec!["--level", "compact"]] {
        let mut args = vec![
            "--workflow-file",
            qwf.to_str().unwrap(),
            "--agent",
            "gemini",
        ];
        args.extend(extra);
        let (v, _) = flow_compile_ok(&ws, &args);
        let content = v["data"]["content"].as_str().unwrap();
        let parsed: toml::Value = toml::from_str(content).expect("gemini TOML must parse");
        assert_eq!(parsed["description"].as_str(), Some("desc ''' untouched"));
        assert!(
            !content.contains("\\'"),
            "must not backslash-escape apostrophes: {content}"
        );
    }

    let out = task_test_cli(
        &ws,
        &[
            "flow",
            "compile",
            "--workflow-file",
            qwf.to_str().unwrap(),
            "--level",
            "bogus",
            "--json",
        ],
    );
    assert!(!out.status.success(), "invalid --level must exit non-zero");
    let out_apply = task_test_cli(
        &ws,
        &[
            "flow",
            "compile",
            "--workflow-file",
            qwf.to_str().unwrap(),
            "--apply",
            "--agent",
            "claude",
            "--level",
            "bogus",
        ],
    );
    assert!(
        !out_apply.status.success(),
        "invalid --level with --apply must exit non-zero"
    );
}

#[cfg(unix)]
#[test]
fn flow_compile_rejects_symlink_parent_without_blocking_other_clients() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let wf = flow_context_write_def(dir.path(), "s.json", flow_compile_test_def(true));
    let wfs = wf.to_str().unwrap();

    let home = dir.path().join(".cli-env-ws").join("home");
    let codex_dir = home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let outside = dir.path().join("codex-external-skills");
    fs::create_dir_all(&outside).unwrap();
    symlink(&outside, codex_dir.join("skills")).unwrap();

    let (v, _) = flow_compile_ok(
        &ws,
        &[
            "--workflow-file",
            wfs,
            "--apply",
            "--level",
            "compact",
            "--agent",
            "claude,codex",
        ],
    );
    let items = v["data"].as_array().unwrap();
    assert_eq!(flow_compile_find_mount(items, "codex")["action"], "error");
    assert_eq!(
        flow_compile_find_mount(items, "claude-code")["action"],
        "create"
    );
    let claude_target = PathBuf::from(
        flow_compile_find_mount(items, "claude-code")["target_path"]
            .as_str()
            .unwrap(),
    );
    assert!(claude_target.is_file());
    assert!(!outside.join("flow-fc-demo").exists());
}

#[test]
fn flow_compile_rejects_invalid_args_and_preserves_legacy_flow_enable() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    let def = flow_compile_test_def(true);
    let wf = flow_context_write_def(dir.path(), "inv.json", def.clone());
    let wfs = wf.to_str().unwrap();

    for extra in [
        vec!["--workflow", "fc-demo", "--workflow-file", wfs],
        vec!["--workflow-file", wfs, "--preview", "--apply"],
        vec!["--workflow-file", wfs, "--visit", "0"],
        vec!["--workflow-file", wfs, "--attempt", "0"],
        vec!["--workflow-file", wfs, "--level", "summary"],
        vec!["--workflow-file", wfs, "--agent", "claude,codex"],
    ] {
        let mut args = vec!["flow", "compile"];
        args.extend(extra);
        let out = task_test_cli(&ws, &args);
        assert!(
            !out.status.success(),
            "expected failure for {:?}, got success",
            args
        );
    }

    let store_dir = dir
        .path()
        .join(".cli-env-ws")
        .join("home")
        .join(".agents")
        .join("workflows");
    fs::create_dir_all(&store_dir).unwrap();
    let toml_val: toml::Value = serde_json::from_value(def).unwrap();
    fs::write(
        store_dir.join("fc-demo.toml"),
        toml::to_string(&toml_val).unwrap(),
    )
    .unwrap();

    let en = task_test_cli(&ws, &["flow", "enable", "fc-demo", "--agent", "claude"]);
    assert!(
        en.status.success(),
        "legacy flow enable failed: {}",
        String::from_utf8_lossy(&en.stderr)
    );
    let home_skills = dir
        .path()
        .join(".cli-env-ws")
        .join("home")
        .join(".claude")
        .join("skills");
    let legacy_target = home_skills.join("flow-fc-demo").join("SKILL.md");
    assert!(legacy_target.is_file(), "legacy enable must mount SKILL.md");

    let (cv, _) = flow_compile_ok(&ws, &["--workflow", "fc-demo", "--agent", "claude"]);
    assert_eq!(cv["data"]["level"], "compact");
    assert!(
        legacy_target.is_file(),
        "flow compile must not unmount legacy entry"
    );
}

#[test]
fn flow_run_pins_gate_and_supports_explicit_legacy_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = root.join(".agents/workflows");
    fs::create_dir_all(&store).unwrap();
    let live = store.join("worker-lite.toml");
    let original = root.join("original.toml");
    let v1 = r#"id="worker-lite"
name="Lite"
description="pin test"
[[stages]]
id="check"
title="Check"
kind="verify"
instruction="original"
outputs=[]
check_command="exit 0"
"#;
    fs::write(&live, v1).unwrap();
    fs::write(&original, v1).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_preen"))
            .current_dir(root)
            .env("PREEN_HOME_DIR", root)
            .env("PREEN_CONFIG_DIR", root.join("config"))
            .env("PREEN_DATA_DIR", root.join("data"))
            .arg("flow")
            .args(args)
            .arg("--json")
            .output()
            .unwrap()
    };
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let start = |slug: &str| ok(&["start", "worker-lite", "--slug", slug, "--task", "upgrade"]);
    let hash = start("old")["definition_hash"].as_str().unwrap().to_owned();
    start("legacy");
    let state = root.join(".preen/flow/legacy/state.json");
    let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("definition_hash");
    fs::write(&state, legacy.to_string()).unwrap();
    fs::write(
        &live,
        v1.replace("original", "upgraded")
            .replace("outputs=[]", r#"outputs=["tasks.json"]"#),
    )
    .unwrap();
    assert_ne!(start("new")["definition_hash"], hash);
    assert_eq!(ok(&["next", "new"])["status"], "blocked_gate");
    assert_eq!(ok(&["status", "old"])["definition_hash"], hash);
    assert_eq!(ok(&["prompt", "old"])["rendered_instruction"], "original");
    assert!(
        !run(&["pin", "old", "--from", live.to_str().unwrap()])
            .status
            .success()
    );
    fs::remove_file(&live).unwrap();
    let ctx = ok(&[
        "context",
        "--workflow",
        "worker-lite",
        "--stage",
        "check",
        "--slug",
        "old",
        "--audience",
        "host",
    ]);
    assert_eq!(ctx["data"]["definition_hash"], hash);
    assert!(
        ok(&["status", "old"])["execution_guidance"]
            .as_str()
            .unwrap()
            .contains("重复构建")
    );
    assert_eq!(ok(&["next", "old"])["status"], "completed");
    assert!(!run(&["next", "legacy"]).status.success());
    let pin = ["pin", "legacy", "--from", "original.toml"];
    assert_eq!(ok(&pin)["definition_hash"], hash);
    let cache = root
        .join("data/flow-definitions")
        .join(format!("{hash}.json"));
    let raw = fs::read_to_string(&cache).unwrap();
    fs::write(&cache, raw.replace("exit 0", "exit 1")).unwrap();
    assert!(!run(&["next", "legacy"]).status.success());
    fs::remove_file(cache).unwrap();
    assert!(!run(&["status", "legacy"]).status.success());
    ok(&pin);
    assert_eq!(ok(&["next", "legacy"])["status"], "completed");
}

#[test]
fn kimi_cli_end_to_end_mcp_skills_and_flow_lifecycle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_dir = tmp.path().join("config");
    let data_dir = tmp.path().join("data");
    let proj_dir = tmp.path().join("proj");
    let kimi_dir = home.join(".kimi-code");
    let kimi_cfg = kimi_dir.join("mcp.json");
    let kimi_user_skill = kimi_dir.join("skills").join("user-kimi");
    let kimi_proj_skill = proj_dir.join(".kimi-code").join("skills").join("proj-kimi");
    fs::create_dir_all(&kimi_user_skill).unwrap();
    fs::create_dir_all(&kimi_proj_skill).unwrap();
    fs::write(
        &kimi_cfg,
        r#"{
  "mcpServers": {
    "linear": {
      "url": "https://mcp.linear.app/mcp",
      "transport": "http",
      "auth": "oauth",
      "bearerTokenEnvVar": "LINEAR_TOKEN",
      "headers": { "X-Literal": "${RAW_KEEP}" },
      "enabled": true,
      "startupTimeoutMs": 12000
    },
    "off-server": {
      "transport": "stdio",
      "command": "node",
      "args": ["off.js"],
      "enabled": false
    }
  }
}"#,
    )
    .unwrap();
    fs::write(
        kimi_user_skill.join("SKILL.md"),
        "---\nname: user-kimi\ndescription: User Kimi skill\n---\n# User\n",
    )
    .unwrap();
    fs::write(
        kimi_proj_skill.join("SKILL.md"),
        "---\nname: proj-kimi\ndescription: Project Kimi skill\n---\n# Project\n",
    )
    .unwrap();

    // Verify project workspace `.kimi-code/skills` discovery through skill_catalog
    let paths = PreenPaths::for_root(tmp.path());
    let mut reg_cfg = PreenConfig::default();
    reg_cfg
        .add_skill_source(
            &paths,
            proj_dir.to_str().unwrap(),
            Some("Kimi Proj"),
            SkillSourceDirKind::ProjectWorkspace,
            true,
            2,
        )
        .unwrap();
    let catalog = build_skill_catalog(&paths, &reg_cfg.skills, &reg_cfg.skill_sources);
    assert!(catalog.skills.iter().any(|s| s.id == "user-kimi"));
    assert!(catalog.skills.iter().any(|s| s.id == "proj-kimi"));

    let bin = env!("CARGO_BIN_EXE_preen");
    let run_cli = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PREEN_HOME_DIR", &home)
            .env("PREEN_CONFIG_DIR", &cfg_dir)
            .env("PREEN_DATA_DIR", &data_dir)
            .output()
            .expect("run preen cli")
    };

    // 1. Scan using alias `kimi-code-cli` and import MCP + user skill
    let scan = run_cli(&["scan", "--agent", "kimi-code-cli", "--import", "--json"]);
    assert!(
        scan.status.success(),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
    let scan_val: serde_json::Value = serde_json::from_slice(&scan.stdout).unwrap();
    assert_eq!(scan_val["agents"].as_array().unwrap().len(), 1);
    assert_eq!(scan_val["agents"][0]["agent"].as_str(), Some("kimi-cli"));

    // 2. Add HTTP + stdio MCPs via aliases `kimi` / `kimi-code`, verify schema & SSE rejection
    let add_http = run_cli(&[
        "mcp",
        "add",
        "context7",
        "--transport",
        "http",
        "--url",
        "https://mcp.context7.com/mcp",
        "--header",
        "Authorization=Bearer ${env:CTX7_KEY}",
        "--agent",
        "kimi",
        "--json",
    ]);
    assert!(
        add_http.status.success(),
        "{}",
        String::from_utf8_lossy(&add_http.stderr)
    );
    let add_stdio = run_cli(&[
        "mcp",
        "add",
        "time-mcp",
        "--transport",
        "stdio",
        "--command",
        "uvx",
        "--args",
        "mcp-server-time",
        "--env",
        "TZ=UTC",
        "--agent",
        "kimi-code",
        "--json",
    ]);
    assert!(
        add_stdio.status.success(),
        "{}",
        String::from_utf8_lossy(&add_stdio.stderr)
    );
    let kimi_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&kimi_cfg).unwrap()).unwrap();
    assert_eq!(
        kimi_json["mcpServers"]["linear"]["auth"].as_str(),
        Some("oauth")
    );
    assert_eq!(
        kimi_json["mcpServers"]["linear"]["bearerTokenEnvVar"].as_str(),
        Some("LINEAR_TOKEN")
    );
    assert_eq!(
        kimi_json["mcpServers"]["linear"]["startupTimeoutMs"].as_i64(),
        Some(12000)
    );
    assert_eq!(
        kimi_json["mcpServers"]["context7"]["transport"].as_str(),
        Some("http")
    );
    assert_eq!(
        kimi_json["mcpServers"]["context7"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        kimi_json["mcpServers"]["context7"]["headers"]["Authorization"].as_str(),
        Some("Bearer ${env:CTX7_KEY}")
    );
    assert_eq!(
        kimi_json["mcpServers"]["time-mcp"]["transport"].as_str(),
        Some("stdio")
    );
    assert_eq!(
        kimi_json["mcpServers"]["time-mcp"]["enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        kimi_json["mcpServers"]["time-mcp"]["command"].as_str(),
        Some("uvx")
    );
    assert!(kimi_json["mcpServers"]["time-mcp"].get("type").is_none());

    // SSE is supported natively in Kimi Code 2.11.1
    let add_sse = run_cli(&[
        "mcp",
        "add",
        "sse-stream",
        "--transport",
        "sse",
        "--url",
        "https://stream.example.com/sse",
        "--agent",
        "kimi-code",
        "--json",
    ]);
    assert!(
        add_sse.status.success(),
        "{}",
        String::from_utf8_lossy(&add_sse.stderr)
    );
    let kimi_sse_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&kimi_cfg).unwrap()).unwrap();
    assert_eq!(
        kimi_sse_json["mcpServers"]["sse-stream"]["transport"].as_str(),
        Some("sse")
    );
    assert_eq!(
        kimi_sse_json["mcpServers"]["sse-stream"]["enabled"].as_bool(),
        Some(true)
    );

    // 3. Skill create, mount & disable
    let skill_new = run_cli(&[
        "skill",
        "new",
        "kimi-guide",
        "--description",
        "Kimi CLI guide",
        "--body",
        "# Kimi Guide\nUse kimi cleanly.",
        "--agent",
        "kimi",
        "--json",
    ]);
    assert!(
        skill_new.status.success(),
        "{}",
        String::from_utf8_lossy(&skill_new.stderr)
    );
    assert!(kimi_dir.join("skills/kimi-guide/SKILL.md").is_file());
    let skill_dis = run_cli(&[
        "skill",
        "disable",
        "kimi-guide",
        "--agent",
        "kimi-cli",
        "--json",
    ]);
    assert!(skill_dis.status.success());
    assert!(!kimi_dir.join("skills/kimi-guide").exists());

    // 4. Flow compile (compact & full), enable (mount) & disable (remove)
    let wf_dir = home.join(".agents").join("workflows");
    fs::create_dir_all(&wf_dir).unwrap();
    let wf_path = wf_dir.join("kimi-check.toml");
    fs::write(
        &wf_path,
        r#"
id = "kimi-check"
name = "Kimi Check"
description = "Kimi workflow test"
[[stages]]
id = "plan"
title = "Plan"
kind = "task"
instruction = "Inspect repository"
outputs = []
"#,
    )
    .unwrap();

    let compact = run_cli(&[
        "flow",
        "compile",
        "--workflow",
        "kimi-check",
        "--agent",
        "kimi-cli",
        "--level",
        "compact",
        "--json",
    ]);
    assert!(
        compact.status.success(),
        "{}",
        String::from_utf8_lossy(&compact.stderr)
    );
    let compact_val: serde_json::Value = serde_json::from_slice(&compact.stdout).unwrap();
    let compact_body = compact_val["data"]["content"]
        .as_str()
        .expect("flow compile compact content");
    assert!(compact_body.contains("name: flow-kimi-check"));
    assert!(compact_body.contains("disable-model-invocation: true"));

    let full = run_cli(&[
        "flow",
        "compile",
        "--workflow",
        "kimi-check",
        "--agent",
        "kimi-cli",
        "--level",
        "full",
        "--json",
    ]);
    assert!(
        full.status.success(),
        "{}",
        String::from_utf8_lossy(&full.stderr)
    );
    let full_val: serde_json::Value = serde_json::from_slice(&full.stdout).unwrap();
    let full_body = full_val["data"]["content"]
        .as_str()
        .expect("flow compile full content");
    assert!(full_body.contains("name: flow-kimi-check"));
    assert!(full_body.contains("disable-model-invocation: true"));

    let flow_en = run_cli(&["flow", "enable", "kimi-check", "--agent", "kimi", "--json"]);
    assert!(
        flow_en.status.success(),
        "{}",
        String::from_utf8_lossy(&flow_en.stderr)
    );
    let mounted_skill = kimi_dir.join("skills/flow-kimi-check/SKILL.md");
    assert!(mounted_skill.is_file());
    let mounted_body = fs::read_to_string(&mounted_skill).unwrap();
    assert!(mounted_body.contains("disable-model-invocation: true"));

    let flow_dis = run_cli(&[
        "flow",
        "disable",
        "kimi-check",
        "--agent",
        "kimi-code-cli",
        "--json",
    ]);
    assert!(
        flow_dis.status.success(),
        "{}",
        String::from_utf8_lossy(&flow_dis.stderr)
    );
    assert!(!mounted_skill.exists());
}

#[test]
fn route_agent_args_cli_config_pick_flow_and_clear() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg_dir = home.join(".config/preen");
    let data_dir = home.join(".local/share/preen");
    let local_bin = home.join(".local/bin");
    fs::create_dir_all(&local_bin).unwrap();

    let shim_ext = if cfg!(windows) { ".cmd" } else { "" };
    for cmd_name in ["kimi", "omp"] {
        let shim = local_bin.join(format!("{cmd_name}{shim_ext}"));
        if cfg!(windows) {
            fs::write(&shim, "@echo off\r\necho 1.0.0\r\n").unwrap();
        } else {
            fs::write(&shim, "#!/bin/sh\necho \"1.0.0\"\n").unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    let bin = env!("CARGO_BIN_EXE_preen");
    let sep = if cfg!(windows) { ';' } else { ':' };
    let path_env = format!(
        "{}{}{}",
        local_bin.display(),
        sep,
        std::env::var("PATH").unwrap_or_default()
    );

    let run_cli = |args: &[&str]| {
        Command::new(bin)
            .args(args)
            .env("PREEN_HOME_DIR", &home)
            .env("PREEN_CONFIG_DIR", &cfg_dir)
            .env("PREEN_DATA_DIR", &data_dir)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("PATH", &path_env)
            .output()
            .expect("run preen cli")
    };

    let initial_get = run_cli(&["route", "get-agent-args", "--agent", "kimi-cli", "--json"]);
    assert!(
        initial_get.status.success(),
        "{}",
        String::from_utf8_lossy(&initial_get.stderr)
    );
    let initial_json: serde_json::Value = serde_json::from_slice(&initial_get.stdout).unwrap();
    assert_eq!(initial_json["launch_args"], serde_json::json!([]));

    for desired in [r#"["--auto"]"#, r#"["--auto","a b"]"#] {
        let set_out = run_cli(&[
            "route",
            "set-agent-args",
            "--agent",
            "kimi-cli",
            "--args-json",
            desired,
            "--json",
        ]);
        assert!(
            set_out.status.success(),
            "{}",
            String::from_utf8_lossy(&set_out.stderr)
        );
        let get_out = run_cli(&["route", "get-agent-args", "--agent", "kimi-cli", "--json"]);
        assert!(get_out.status.success());
        let get_json: serde_json::Value = serde_json::from_slice(&get_out.stdout).unwrap();
        assert_eq!(
            get_json["launch_args"],
            serde_json::from_str::<serde_json::Value>(desired).unwrap()
        );
        assert_eq!(get_json["agent"].as_str(), Some("kimi-cli"));
    }

    let toml_text = fs::read_to_string(cfg_dir.join("preen.toml")).unwrap();
    let toml_val: toml::Value = toml::from_str(&toml_text).unwrap();
    assert_eq!(
        toml_val["routing"]["agent_args"]["kimi-cli"][1].as_str(),
        Some("a b")
    );

    for bad in [
        r#"["a",1]"#,
        r#""--str""#,
        "null",
        r#"["x\u0000y"]"#,
        "not-json",
    ] {
        let bad_out = run_cli(&[
            "route",
            "set-agent-args",
            "--agent",
            "kimi-cli",
            "--args-json",
            bad,
            "--json",
        ]);
        assert!(!bad_out.status.success(), "should reject {bad}");
        assert_eq!(
            fs::read_to_string(cfg_dir.join("preen.toml")).unwrap(),
            toml_text,
            "invalid args-json must not rewrite preen.toml: {bad}"
        );
    }

    let add_kimi = run_cli(&[
        "route",
        "add-candidate",
        "fast",
        "--agent",
        "kimi-cli",
        "--json",
    ]);
    assert!(add_kimi.status.success());
    let set_omp = run_cli(&[
        "route",
        "set-agent-args",
        "--agent",
        "omp",
        "--args-json",
        r#"["--omp-mode"]"#,
        "--json",
    ]);
    assert!(set_omp.status.success());
    let add_omp = run_cli(&["route", "add-candidate", "code", "--agent", "omp", "--json"]);
    assert!(add_omp.status.success());
    let pick_code = run_cli(&["route", "pick", "--role", "code", "--json"]);
    assert!(pick_code.status.success());
    let pick_code_json: serde_json::Value = serde_json::from_slice(&pick_code.stdout).unwrap();
    assert_eq!(pick_code_json["agent"].as_str(), Some("omp"));
    assert_eq!(
        pick_code_json["launch_args"],
        serde_json::json!(["--omp-mode"])
    );

    let pick = run_cli(&["route", "pick", "--role", "fast", "--json"]);
    assert!(
        pick.status.success(),
        "{}",
        String::from_utf8_lossy(&pick.stderr)
    );
    let pick_json: serde_json::Value = serde_json::from_slice(&pick.stdout).unwrap();
    assert_eq!(pick_json["agent"].as_str(), Some("kimi-cli"));
    assert_eq!(
        pick_json["launch_args"],
        serde_json::json!(["--auto", "a b"])
    );

    fs::create_dir_all(home.join(".agents/workflows")).unwrap();
    fs::write(
        home.join(".agents/workflows/agent-args-role.toml"),
        r#"id = "agent-args-role"
name = "Agent Args Role"
description = "Role launch args"

[[stages]]
id = "work"
title = "Work"
kind = "task"
role = "fast"
instruction = "Do role work"
"#,
    )
    .unwrap();
    fs::write(
        home.join(".agents/workflows/agent-args-pinned.toml"),
        r#"id = "agent-args-pinned"
name = "Agent Args Pinned"
description = "Pinned launch args"

[[stages]]
id = "work"
title = "Work"
kind = "task"
role = "code"
pinned_agent = "kimi-cli"
instruction = "Do pinned work"
"#,
    )
    .unwrap();

    let proj = tmp.path().join("proj");
    fs::create_dir_all(&proj).unwrap();
    for (wf_id, slug, expected_agent, expected_args) in [
        (
            "agent-args-role",
            "role-launch",
            "kimi-cli",
            serde_json::json!(["--auto", "a b"]),
        ),
        (
            "agent-args-pinned",
            "pinned-launch",
            "kimi-cli",
            serde_json::json!(["--auto", "a b"]),
        ),
    ] {
        let start = run_cli(&[
            "flow",
            "start",
            wf_id,
            "--slug",
            slug,
            "--task",
            "verify launch args",
            "--cwd",
            proj.to_str().unwrap(),
            "--json",
        ]);
        assert!(
            start.status.success(),
            "{}",
            String::from_utf8_lossy(&start.stderr)
        );
        let start_json: serde_json::Value = serde_json::from_slice(&start.stdout).unwrap();
        assert_eq!(
            start_json["resolved_route"]["agent"].as_str(),
            Some(expected_agent)
        );
        assert_eq!(start_json["resolved_route"]["launch_args"], expected_args);
    }

    let clear = run_cli(&[
        "route",
        "set-agent-args",
        "--agent",
        "kimi-cli",
        "--args-json",
        "[]",
        "--json",
    ]);
    assert!(
        clear.status.success(),
        "{}",
        String::from_utf8_lossy(&clear.stderr)
    );

    let after_clear_get = run_cli(&["route", "get-agent-args", "--agent", "kimi-cli", "--json"]);
    let after_clear_json: serde_json::Value =
        serde_json::from_slice(&after_clear_get.stdout).unwrap();
    assert_eq!(after_clear_json["launch_args"], serde_json::json!([]));

    let after_clear_pick = run_cli(&["route", "pick", "--role", "fast", "--json"]);
    let after_clear_pick_json: serde_json::Value =
        serde_json::from_slice(&after_clear_pick.stdout).unwrap();
    assert_eq!(after_clear_pick_json["agent"].as_str(), Some("kimi-cli"));
    assert_eq!(after_clear_pick_json["launch_args"], serde_json::json!([]));
}
