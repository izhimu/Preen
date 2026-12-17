---
name: preen
description: 在 Preen 中集中查询与管理本机多 AI 编程客户端（Claude Code、Codex CLI、Gemini CLI、Cursor、Windsurf、OpenCode、Cline）的本地 Skills（SKILL.md）与 MCP 服务：扫描本机客户端状态与未纳管项、从本地目录或 GitHub 仓库导入与更新 Skills、新增或探测 MCP 服务握手与上下文 Token 开销、按客户端即时无损启用或停用任意 Skill 与 MCP 服务。用户询问本机安装了哪些 Skills 或 MCP、需要跨客户端同步开启/关闭技能或 MCP 服务、或排查 MCP 连通性与 Token 占用时使用。
tags: [skills, mcp, agent-tooling, preen]
---

# Preen 本地多客户端 Skills 与 MCP 服务管理

`preen` 通过 `--json` 全局参数向 `stdout` 输出结构化 JSON，所有配置修改均基于托管账本（`state.json`）与格式保真 AST / 保序 JSON 原位写入，并自动保留写前滚动备份，**绝不破坏宿主客户端的手写注释、登录态或未纳管配置**。

支持的客户端标识（`--agent` 参数可传单个或逗号分隔列表，或传 `all`）：
- `claude` / `claude-code`（`~/.claude.json` · `~/.claude/skills/`）
- `codex`（`~/.codex/config.toml` · `~/.codex/skills/`）
- `gemini` / `gemini-cli`（`~/.gemini/settings.json` · `~/.gemini/skills/`）
- `cursor`（`~/.cursor/mcp.json` · `~/.cursor/skills/`）
- `windsurf`（`~/.codeium/windsurf/mcp_config.json` · `~/.codeium/windsurf/skills/`）
- `opencode`（`~/.config/opencode/opencode.json` · `~/.config/opencode/skills/`）
- `cline`（VS Code `cline_mcp_settings.json` · `~/.cline/skills/`）

## 1. 扫描本机客户端与一键导入现有配置

```sh
preen scan --json
preen scan --import --json
preen scan --import --agent claude --json
```

- `scan --json` 只读检查 7 大客户端是否已安装、当前已托管的 Skills / MCP 列表以及外部手写未纳管条目。
- `scan --import` 将已检出客户端中现有的未纳管 Skills 与 MCP 服务去重导入至 `preen.toml` 与统一技能库（执行导入前请先向用户确认）。

## 2. 查询、导入、更新与按客户端启停 Skills

```sh
preen skill list --json
preen skill import /path/to/skill-dir --agent claude,codex --json
preen skill import https://github.com/anthropics/skills/tree/main/skills/webapp-testing --agent claude,gemini --json
preen skill update --all --json
preen skill new my-workflow --description "项目专属检查流" --tags rust,ci --json
preen skill enable my-workflow --agent claude,codex,cursor --json
preen skill disable my-workflow --agent cursor --json
preen skill remove my-workflow --purge --json
```

- `skill import` 同时支持**本地目录**、**Git 仓库 URL**、**GitHub 子目录树 URL**（自动识别分支与 `subpath`）以及 `owner/repo[/subpath]` 简写。
- `skill update <id>` 或 `skill update --all` 从上游 Git 仓库拉取最新提交并刷新技能内容。
- `skill enable` / `skill disable` 即时在目标客户端 `skills/` 下建立或移除符号链接（Windows 无权限时自动回退原子目录复制）。

## 3. 查询、新增、按客户端启停 MCP 服务与握手诊断

```sh
preen mcp list --json
preen mcp add waldo --transport http --url http://127.0.0.1:8787/mcp --header "Authorization=Bearer \${env:WALDO_TOKEN}" --agent claude,codex --json
preen mcp add filesystem --transport stdio --command npx --args "-y,@modelcontextprotocol/server-filesystem,/workspace" --agent claude --json
preen mcp enable waldo --agent gemini,cursor,windsurf,opencode --json
preen mcp disable waldo --agent cursor --json
preen doctor --json
preen doctor waldo --timeout-secs 8 --json
```

- 敏感凭据优先使用 `${env:VAR}` 占位符引用环境变量，避免将明文密钥硬编码进配置文件。
- `preen doctor` 按需发起真实 JSON-RPC `initialize` 与 `tools/list` 握手，返回连通耗时（`latency_ms`）、工具清单（`tools`）以及常驻系统提示词 **Schema Token 开销估算（`estimated_tokens`）**。
