# Changelog

## 0.1.3 - 2026-12-30

- Added Kimi Code CLI (`kimi-cli`) adapter and lifecycle management support, expanding coverage to 17 coding clients (15 Skills + MCP, 2 MCP-only) and 22 managed AI agents.
- Pinned running workflow instances to SHA-256 snapshots of their start-time definitions under `flow-definitions/`, added `preen flow pin <slug> --from <path>` to recover legacy runs, and resolved `flow context --workflow <id> --slug <slug>` against the pinned definition.
- Added `execution_guidance` hints for workflow dispatches.

## 0.1.2 - 2026-12-24

- Added Sidecar workflow CLI commands and options (`flow prompt`, `flow compile`, `flow context`, `flow task`, `flow snapshot`, and `--artifact-dir` / `--write-prompt` / `--skip-checks`) so hosts execute agents while Preen manages routing, prompts, state, and deterministic gates.
- Removed legacy execution backends (`direct-cli`, `host-native`, `custom-bridge`) and the built-in headless runner, together with `preen route backend`, `preen flow step-run`, `preen flow approve`, and the stage approval gate (`require_approval`).
- Saving `preen.toml` now silently drops legacy `[routing]` fields `backend` and `bridge_command_template` (still accepted on load/import); re-saving workflows likewise drops `require_approval`, and route results replace `backend` with optional `cooled`.
- **Migration**: remove backend/bridge settings and approval gates from workflow TOML, let the host spawn agents and manage terminals/worktrees, generate delegated prompts with `preen flow prompt --write` when needed, and pass the same `--artifact-dir` to every `start`/`status`/`prompt`/`next` call (use `--skip-checks` only after external CI verification, and handle `resolved_route.cooled == true` without retry loops).

## 0.1.1 - 2026-12-21

- Adopted fullscreen-responsive logical viewport layout, dynamic pane sizing, adaptive card columns, and resizable Settings Workbench (`920×640` base up to `1280×860`).
- Expanded cross-platform self-updater (`macos.rs`, `windows.rs`), Stage DAG workflow execution, client adapters, MCP probing, skill store/sync, agent lifecycle management, built-in `preen` skill references, and adapter/CLI E2E tests.
- Updated `perch-ui` dependency to `3b93580` (`v0.1.1`).

## 0.1.0

- **16-Client Non-Destructive Skills & MCP Engine**: Unified local management across **Claude Code**, **Codex CLI**, **Gemini CLI**, **Oh My Pi (OMP)**, **Pi Coding Agent**, **Antigravity**, **Cursor**, **Windsurf**, **OpenCode**, **VS Code / Copilot**, **Cline**, **Roo Code**, **Kiro**, **Trae**, **Zed**, and **Claude Desktop** with comment-preserving JSONC top-level splicing, `toml_edit` AST updates, re-entrant cross-process file locks (`.preen-registry.lock`), v2 ownership ledger (`state.json`), and pre-write rolling backups (`backups/<agent>/`) with one-click snapshot restoration.
- **Standard `~/.agents/skills` Store, Official Built-in `preen` Skill & Git Lifecycle**: Default open-standard `~/.agents/skills` repository with custom external directories/project workspaces (`[[skill_sources]]`), non-destructive in-place adoption (`preen skill adopt`), one-click external symlink materialization (`preen skill consolidate`), Git / GitHub subdirectory tree imports & updates, and on-demand installation of the embedded official `preen` Skill (`preen skill install-self`).
- **On-Demand MCP Handshake & Context Token Probing**: Live JSON-RPC `initialize` + `tools/list` probing (`preen doctor` and desktop Probe button) across `stdio`, `Streamable HTTP`, and `HTTP SSE` servers with latency measurement, tool listing, and system-prompt Schema Token overhead estimation.
- **21-Agent Inventory, Uninstall & Safe Storage Cleanup**: Multi-channel binary & data directory discovery across 21 CLI and desktop IDE agents with channel-aware binary uninstallation (`uninstall`) and symlink-safe two-tier cleanup (`SafeSlim` & snapshot-backed `FullReset`).
- **Zero-Preset Provider Quota Pools, Role Router & Deterministic Stage DAG Workflows**: Serverless `quota.json` ledger with cross-cycle read-time auto-unlock and independent per-model 429 cooldowns; semantic role routing (`preen route pick`) and multi-stage file/test/approval-gated workflows (`~/.agents/workflows/*.toml`) with transparent background GUI persistence, native `.toml` Import/Export dialogs, and cross-client native trigger compilation.
- **Amethyst GPUI 0.3 Desktop Workbench**: Frameless cross-platform desktop UI built on `gpui = "=0.3.0"` + `gpui_platform = "=0.3.0"` and `perch-ui` featuring Preen's **Amethyst** dark/light brand themes + 8 IDE themes, bilingual **简体中文 / English** live switching, 6-view full-height navigation (`Overview`, `Skills`, `MCP`, `Agents`, `Providers`, `Workflows`), `860×620` tabbed per-client batch configuration modal, resident system tray, `Ctrl+K` / `⌘K` Command Palette, and the unified `920×640px` Master-Detail Settings Workbench with SHA-256 verified self-update.
