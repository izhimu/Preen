use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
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
fn all_sixteen_adapters_scan_import_mount_roundtrip_and_backup_restore() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = PreenPaths::for_root(tmp.path());

    // 1. Seed pre-existing handwritten configs across all 16 mainstream Agents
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

    // 2. Scan & deduplicated import across all 16 agents
    let mut config = PreenConfig::default();
    let mut ledger = OwnershipLedger::default();
    let report =
        scan_host_agents(&paths, &mut config, &mut ledger, Some(None)).expect("scan --import");

    assert_eq!(report.agents.len(), 16);
    assert!(
        report
            .agents
            .iter()
            .all(|s| s.detection_status == DetectionStatus::Configured && s.parse_error.is_none()),
        "all 16 seeded agents must be detected without parse errors"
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
    ] {
        assert!(
            config.mcp_servers.contains_key(key),
            "missing imported MCP `{key}`"
        );
    }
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

    // 4. Upsert HTTP MCP with `${env:API_GW_TOKEN}` across all 16 agents
    let gw_mcp = McpServerEntry {
        transport: McpTransport::Http,
        description: Some("Unified gateway".into()),
        url: Some("http://127.0.0.1:8787/mcp".into()),
        headers: BTreeMap::from([("Authorization".into(), "Bearer ${env:API_GW_TOKEN}".into())]),
        agents: all_agents.clone(),
        ..Default::default()
    };
    upsert_managed_mcp(&paths, &mut config, &mut ledger, "gateway", gw_mcp)
        .expect("upsert gateway across all 16 agents");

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

    // 5. SSE capability guard: Codex, Antigravity & Pi skipped cleanly with warnings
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
backend = "direct-cli"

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

    // Verify `flow step-run` against a modern `codex-cli 0.178.0` shim and a legacy `codex-cli` shim!
    let codex_shim = local_bin.join(format!("codex{shim_ext}"));
    if cfg!(windows) {
        fs::write(
            &codex_shim,
            concat!(
                "@echo off\r\n",
                "if \"%~1\"==\"exec\" if \"%~2\"==\"--help\" (\r\n",
                "  echo Usage: codex exec [OPTIONS] [PROMPT]\r\n",
                "  echo   -c, --config ^<key=value^>\r\n",
                "  echo   -m, --model ^<MODEL^>\r\n",
                "  echo   -s, --sandbox ^<SANDBOX_MODE^>\r\n",
                "  echo       --approve-for-me\r\n",
                "  echo       --worktree\r\n",
                "  echo       --trust\r\n",
                "  echo       --skip-git-repo-check\r\n",
                "  exit /b 0\r\n",
                ")\r\n",
                "echo MODERN_ARGS:%*\r\n",
                "if not exist .preen\\flow\\codex-run mkdir .preen\\flow\\codex-run\r\n",
                "echo Patch Notes> .preen\\flow\\codex-run\\patch-notes.md\r\n"
            ),
        )
        .unwrap();
    } else {
        fs::write(
            &codex_shim,
            r##"#!/bin/sh
if [ "$1" = "exec" ] && [ "$2" = "--help" ]; then
  cat <<'EOF'
Usage: codex exec [OPTIONS] [PROMPT]
Options:
  -c, --config <key=value>  Deprecated.
  -m, --model <MODEL>
  -s, --sandbox <SANDBOX_MODE>
      --approve-for-me
      --worktree
      --trust
      --skip-git-repo-check
EOF
  exit 0
fi
printf "MODERN_ARGS:%s\n" "$*"
mkdir -p .preen/flow/codex-run
echo "Patch Notes" > .preen/flow/codex-run/patch-notes.md
"##,
        )
        .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&codex_shim, fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Initialize a fake `.git` folder inside `proj` so `--worktree` is forwarded cleanly
    fs::create_dir_all(proj.join(".git")).unwrap();
    let rev_start = run_cli(&[
        "flow",
        "start",
        "cross-agent-review",
        "--slug",
        "codex-run",
        "--task",
        "Verify codex 0.178 flags",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(rev_start.status.success());

    let step_modern = run_cli(&[
        "flow",
        "step-run",
        "codex-run",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        step_modern.status.success(),
        "{}",
        String::from_utf8_lossy(&step_modern.stderr)
    );
    let modern_res: serde_json::Value = serde_json::from_slice(&step_modern.stdout).unwrap();
    let modern_out = modern_res["output"].as_str().unwrap_or("");
    assert!(
        modern_out.contains("-m gpt-6.3-astra"),
        "expected `-m gpt-6.3-astra`, got: {modern_out}"
    );
    assert!(
        modern_out.contains("--approve-for-me")
            && modern_out.contains("--trust")
            && modern_out.contains("--worktree"),
        "expected headless safety & worktree flags, got: {modern_out}"
    );
    assert!(
        !modern_out.contains("-c model="),
        "must not emit deprecated `-c model=` on modern codex-cli: {modern_out}"
    );

    // Also verify `~/.codex/config.toml` preserved comments and gained `[projects."<proj>"].trust_level = "trusted"`
    let codex_toml_after = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_toml_after.contains("# Handwritten Codex config"));
    assert!(codex_toml_after.contains("trust_level = \"trusted\""));

    // Now swap `codex` shim to a legacy `codex-cli` lacking `-m` / `--approve-for-me` / `--worktree`
    if cfg!(windows) {
        fs::write(
            &codex_shim,
            concat!(
                "@echo off\r\n",
                "if \"%~1\"==\"exec\" if \"%~2\"==\"--help\" (\r\n",
                "  echo Usage: codex exec [OPTIONS] [PROMPT]\r\n",
                "  echo   -c, --config ^<key=value^>\r\n",
                "  echo       --full-auto\r\n",
                "  echo   -s, --sandbox ^<SANDBOX_MODE^>\r\n",
                "  exit /b 0\r\n",
                ")\r\n",
                "echo LEGACY_ARGS:%*\r\n"
            ),
        )
        .unwrap();
    } else {
        fs::write(
            &codex_shim,
            r#"#!/bin/sh
if [ "$1" = "exec" ] && [ "$2" = "--help" ]; then
  cat <<'EOF'
Usage: codex exec [OPTIONS] [PROMPT]
Options:
  -c, --config <key=value>
      --full-auto
  -s, --sandbox <SANDBOX_MODE>
EOF
  exit 0
fi
printf "LEGACY_ARGS:%s\n" "$*"
"#,
        )
        .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&codex_shim, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let step_legacy = run_cli(&[
        "flow",
        "step-run",
        "codex-run",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        step_legacy.status.success(),
        "{}",
        String::from_utf8_lossy(&step_legacy.stderr)
    );
    let legacy_res: serde_json::Value = serde_json::from_slice(&step_legacy.stdout).unwrap();
    let legacy_out = legacy_res["output"].as_str().unwrap_or("");
    let legacy_out_norm = legacy_out.replace("\\\"", "\"");
    let has_model_override = legacy_out_norm.contains("-c model=\"gpt-6.3-astra\"")
        || legacy_out_norm.contains("-c \"model=\"\"gpt-6.3-astra\"\"\"");
    assert!(
        has_model_override && legacy_out_norm.contains("--full-auto"),
        "expected legacy fallback flags, got: {legacy_out}"
    );
    assert!(
        !legacy_out.contains("--approve-for-me") && !legacy_out.contains("--worktree"),
        "must not pass unsupported modern flags to legacy codex-cli: {legacy_out}"
    );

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
    use preen::core::workflow::{approve_current_stage_checked, load_workflow_definition};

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

    let def = load_workflow_definition(&paths, "superpowers-lite", None).unwrap();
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

    // 1) Non-interactive subprocess calling `preen flow approve` must be blocked!
    let ai_approve = run_cli(&[
        "flow",
        "approve",
        "fix-typo",
        "--cwd",
        proj.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        !ai_approve.status.success(),
        "non-TTY subprocess `flow approve` must be rejected to prevent AI self-approval"
    );

    // 2) Pre-approving via GUI helper BEFORE `01-design.md` exists must ALSO fail!
    assert!(
        approve_current_stage_checked(&proj, &def, "fix-typo").is_err(),
        "pre-approval before required output exists must fail"
    );

    // Write `01-design.md`, approve via checked human gate -> conditional transition skips `plan` -> `implement`!
    fs::write(s_dir.join("01-design.md"), "# Micro-spec\nFix label.\n").unwrap();
    approve_current_stage_checked(&proj, &def, "fix-typo").unwrap();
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
    approve_current_stage_checked(&proj, &def, "multi-mod").unwrap();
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
