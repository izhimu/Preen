use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    process::Command,
};

use preen::{
    adapters::adapter_for,
    core::{
        apply::{
            delete_managed_mcp, delete_managed_skill, scan_host_agents, set_mcp_agents_enabled,
            set_skill_agents_enabled, upsert_managed_mcp,
        },
        model::{AgentId, McpServerEntry, McpTransport},
        registry::{OwnershipLedger, PreenConfig},
        skill_store::create_new_skill,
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
fn four_agent_scan_import_mount_and_backup_restore_end_to_end() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = PreenPaths::for_root(tmp.path());

    // 1. Seed pre-existing handwritten configs & skills across all 4 host Agents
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
    "handwritten-claude": {
      "command": "node",
      "args": ["claude-only.js"]
    }
  }
}"#,
    )
    .expect("seed claude.json");

    let codex_cfg = adapter_for(AgentId::Codex).config_path(&paths);
    fs::create_dir_all(codex_cfg.parent().unwrap()).unwrap();
    fs::write(
        &codex_cfg,
        r#"# User's handwritten Codex config
model = "gpt-5-codex"

[mcp_servers.filesystem]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/workspace"]

# Keep this comment intact!
[projects."/home/dev/demo"]
trust_level = "trusted"
"#,
    )
    .expect("seed codex config.toml");

    let gemini_cfg = adapter_for(AgentId::GeminiCli).config_path(&paths);
    fs::create_dir_all(gemini_cfg.parent().unwrap()).unwrap();
    fs::write(
        &gemini_cfg,
        r#"{
  "selectedAuthType": "oauth-personal",
  "mcpServers": {
    "gemini-docs": {
      "httpUrl": "https://docs.example.com/mcp"
    }
  }
}"#,
    )
    .expect("seed gemini settings.json");

    let cursor_cfg = adapter_for(AgentId::Cursor).config_path(&paths);
    fs::create_dir_all(cursor_cfg.parent().unwrap()).unwrap();
    fs::write(
        &cursor_cfg,
        r#"{
  "mcpServers": {
    "cursor-sse": {
      "url": "http://127.0.0.1:8788/sse"
    }
  }
}"#,
    )
    .expect("seed cursor mcp.json");

    let windsurf_cfg = adapter_for(AgentId::Windsurf).config_path(&paths);
    fs::create_dir_all(windsurf_cfg.parent().unwrap()).unwrap();
    fs::write(
        &windsurf_cfg,
        r#"{
  "mcpServers": {
    "windsurf-remote": {
      "serverUrl": "https://mcp.windsurf.example/mcp"
    }
  }
}"#,
    )
    .expect("seed windsurf mcp_config.json");

    let opencode_cfg = adapter_for(AgentId::OpenCode).config_path(&paths);
    fs::create_dir_all(opencode_cfg.parent().unwrap()).unwrap();
    fs::write(
        &opencode_cfg,
        r#"{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "opencode-local": {
      "type": "local",
      "command": ["uvx", "mcp-server-git"],
      "environment": { "GIT_TRACE": "0" },
      "enabled": true
    }
  }
}"#,
    )
    .expect("seed opencode.json");

    let cline_cfg = adapter_for(AgentId::Cline).config_path(&paths);
    fs::create_dir_all(cline_cfg.parent().unwrap()).unwrap();
    fs::write(
        &cline_cfg,
        r#"{
  "mcpServers": {
    "cline-http": {
      "type": "streamableHttp",
      "url": "http://127.0.0.1:8900/mcp",
      "disabled": false
    }
  }
}"#,
    )
    .expect("seed cline_mcp_settings.json");

    // Seed an existing unmanaged skill in Claude Code & Codex with identical content
    for agent in [AgentId::ClaudeCode, AgentId::Codex] {
        let skill_dir = adapter_for(agent).skills_dir(&paths).join("code-review");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: code-review\ndescription: Unified review checklist\n---\n# Review\nCheck edge cases.\n",
        )
        .unwrap();
    }

    // 2. Scan & deduplicated import
    let mut config = PreenConfig::default();
    let mut ledger = OwnershipLedger::default();
    let report =
        scan_host_agents(&paths, &mut config, &mut ledger, Some(None)).expect("scan --import");

    // `filesystem` existed identically in Claude + Codex -> deduplicated to 1 entry with both Agents enabled!
    let fs_mcp = config.mcp_servers.get("filesystem").expect("filesystem imported");
    assert!(fs_mcp.agents.contains(&AgentId::ClaudeCode));
    assert!(fs_mcp.agents.contains(&AgentId::Codex));
    assert!(config.mcp_servers.contains_key("handwritten-claude"));
    assert!(config.mcp_servers.contains_key("gemini-docs"));
    assert!(config.mcp_servers.contains_key("cursor-sse"));
    assert!(config.mcp_servers.contains_key("windsurf-remote"));
    assert!(config.mcp_servers.contains_key("opencode-local"));
    assert!(config.mcp_servers.contains_key("cline-http"));

    // `code-review` skill imported once with both ClaudeCode and Codex linked
    let review_skill = config.skills.get("code-review").expect("code-review imported");
    assert!(review_skill.agents.contains(&AgentId::ClaudeCode));
    assert!(review_skill.agents.contains(&AgentId::Codex));
    assert_eq!(report.total_unmanaged, 0, "after import, zero unmanaged items remain");

    // 3. Create a brand new skill & MCP and toggle across all 4 Agents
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
    set_skill_agents_enabled(&paths, &mut config, &mut ledger, "rust-audit", &all_agents, true)
        .expect("mount skill on all 4 agents");

    for agent in AgentId::ALL {
        let mounted = adapter_for(agent)
            .skills_dir(&paths)
            .join("rust-audit")
            .join("SKILL.md");
        assert!(mounted.is_file(), "mounted SKILL.md missing for {agent:?}");
    }

    let waldo_mcp = McpServerEntry {
        transport: McpTransport::Http,
        description: Some("Remote MCP gateway".into()),
        command: None,
        args: Vec::new(),
        url: Some("http://127.0.0.1:8787/mcp".into()),
        env: BTreeMap::new(),
        headers: BTreeMap::from([("Authorization".into(), "Bearer ${env:WALDO_TOKEN}".into())]),
        agents: all_agents.clone(),
    };
    upsert_managed_mcp(&paths, &mut config, &mut ledger, "waldo-remote", waldo_mcp)
        .expect("upsert waldo-remote across all 4 agents");

    // Verify Codex comments & handwritten sections survived untouched
    let codex_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_after.contains("# User's handwritten Codex config"));
    assert!(codex_after.contains("# Keep this comment intact!"));
    assert!(codex_after.contains("[mcp_servers.waldo-remote]"));

    // Verify Gemini non-MCP `selectedAuthType` & OpenCode `$schema` survived untouched
    let gemini_after = fs::read_to_string(&gemini_cfg).unwrap();
    assert!(gemini_after.contains("\"selectedAuthType\": \"oauth-personal\""));
    assert!(gemini_after.contains("\"waldo-remote\""));
    let opencode_after = fs::read_to_string(&opencode_cfg).unwrap();
    assert!(opencode_after.contains("\"$schema\": \"https://opencode.ai/config.json\""));
    assert!(opencode_after.contains("\"waldo-remote\""));

    // Verify bundled skills/preen/SKILL.md passes frontmatter validation
    let bundled_skill_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/preen");
    let parsed_bundled =
        preen::core::skill_store::validate_skill_dir(&bundled_skill_dir).expect("bundled SKILL.md");
    assert_eq!(parsed_bundled.name.as_deref(), Some("preen"));

    // 4. Disable & remove `waldo-remote` and `rust-audit`, ensuring handwritten entries remain
    set_mcp_agents_enabled(
        &paths,
        &mut config,
        &mut ledger,
        "waldo-remote",
        &BTreeSet::from([AgentId::Codex]),
        false,
    )
    .expect("disable on codex");
    assert!(!fs::read_to_string(&codex_cfg).unwrap().contains("waldo-remote"));

    delete_managed_mcp(&paths, &mut config, &mut ledger, "waldo-remote")
        .expect("delete waldo-remote");
    delete_managed_skill(&paths, &mut config, &mut ledger, "rust-audit", true)
        .expect("delete rust-audit");

    for agent in AgentId::ALL {
        assert!(
            !adapter_for(agent)
                .skills_dir(&paths)
                .join("rust-audit")
                .exists()
        );
    }

    // 5. Verify rolling backup exists & restores cleanly
    let restored_from = restore_latest_backup(
        &codex_cfg,
        &paths.agent_backup_dir(AgentId::Codex),
    )
    .expect("restore latest codex backup");
    assert!(restored_from.is_file());

    // 6. Smoke test CLI binary in isolated PREEN_TEST_ROOT via env override or `--help` / `scan --json`
    let bin = env!("CARGO_BIN_EXE_preen");
    let help_out = Command::new(bin).arg("--help").output().expect("run preen --help");
    assert!(help_out.status.success());
    let stdout = String::from_utf8_lossy(&help_out.stdout);
    assert!(stdout.contains("scan"));
    assert!(stdout.contains("skill"));
    assert!(stdout.contains("mcp"));
    assert!(stdout.contains("doctor"));
    assert!(stdout.contains("update"));

    let ver_out = Command::new(bin)
        .arg("--version")
        .output()
        .expect("run preen --version");
    assert!(ver_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&ver_out.stdout).trim(),
        format!("Preen {}", env!("CARGO_PKG_VERSION"))
    );
}
