---
name: preen
description: 在 Preen 中通过结构化 CLI 数据接口统一管理本地 17 款 AI 客户端的 Skills 与 MCP 服务、22 款 Agent 安装盘点与缓存瘦身、供应商实时额度/429 冷却避让、语义角色选路与确定性阶段门禁 DAG 工作流。用户要求查看/创建/启停/迁入 Skills 或 MCP、排查 MCP 握手与 Token 占用、盘点或清理本机 AI Agent、上报或查询供应商额度与冷却、按角色选出最优可用 Agent/模型，或直接通过数据创建与推进多阶段工作流时使用。
tags:
  - preen
  - skills
  - mcp
  - agents
  - routing
  - workflow
---

# Preen 本地 AI 资产、额度路由与阶段工作流管理

`preen` 是无后台守护进程（Zero-Daemon）的跨平台本地 AI 资产与编排工具，所有子命令均支持 `--json` 结构化输出，内部通过跨进程排他文件锁与桌面端并发安全协同。

## 核心红线与精确标识符字典

- **纯结构化交互**：始终附加 `--json`；创建或修改资产与工作流必须走 CLI 参数或 `--stdin` / `--data`，**严禁绕过 CLI 直接手改或删除 `preen.toml`、`state.json` 及 `~/.agents/workflows/*.toml`**。
- **非破坏参数铁律**：未经用户明确授权，**严禁**传入 `--purge`、`--full-reset` 等破坏性参数。
- **旁路边界**：Preen 只编译触发器、选路、记录冷却并推进状态门禁；Agent 子进程、终端与 Git worktree 均由宿主管理。
- **17 款配置同步客户端 ID（`--agent`）**：
  - **Skills + MCP（15 款）**：`claude-code`（`claude`）、`codex`、`gemini-cli`（`gemini`）、`omp`（`oh-my-pi`）、`pi`（`pi-coding-agent`）、`antigravity`、`cursor`、`windsurf`、`opencode`、`vscode-copilot`（`vscode`）、`cline`、`roo-code`（`roo`）、`kiro`、`trae`、`kimi-cli`（`kimi`）
  - **仅 MCP（2 款）**：`zed`、`claude-desktop`
  - **通配符**：`detected`（本机已检出）、`universal`（仅限 Skill，标准库 `~/.agents/skills`）、`all`
  - **`kimi-cli` 补充（Kimi Code CLI 2.11.1）**：别名 `kimi`、`kimi-code`、`kimi-code-cli`；安装渠道为原生 `~/.kimi-code/bin/kimi` 或 npm `@moonshot-ai/kimi-code`（[官方 npm 包](https://www.npmjs.com/package/@moonshot-ai/kimi-code)）；数据目录 `KIMI_CODE_HOME` 默认 `~/.kimi-code`；`mcp.json` 支持 `stdio` / `http` / `sse`，技能目录为 `skills/`。
- **22 款受管 Agent ID（`agent` / `provider --agents` / `route` / `pinned_agent`）**：
  `claude-code`、`codex`、`gemini-cli`、`opencode`、`pi`、`omp`、`openclaw`、`qwen-code`、`goose`、`aider`、`droid`、`amp`、`crush`、`kiro-cli`、`kimi-cli`、`antigravity`、`cursor`、`windsurf`、`claude-desktop`、`trae`、`zed`、`vscode`

## 1. 扫描、自动纳管与备份回滚

```sh
preen scan [--verbose] --json
preen auto --dry-run --json
preen auto [--distribute] [--agent detected] [--on-conflict skip|rename|prefer-preen|prefer-agent] --json
preen backup list --json
preen backup restore <agent-id> --json
```

## 2. Skills 统一技能仓库（`~/.agents/skills`）

```sh
preen skill list [--all | --external | --drifted] --json
preen skill show <skill-id> --json
cat <<'EOF' | preen skill new <skill-id> --description "<触发场景与职责>" --tags t1,t2 --stdin --agent detected,universal --json
# 技能正文
EOF
preen skill import <github-tree-url-or-local-dir> [--id <slug>] [--agent detected,universal] --json
preen skill adopt <skill-id-or-dir> [--copy] [--agent detected,universal] --json
preen skill consolidate [<skill-id> | --all] --json
preen skill enable <skill-id> --agent detected,universal --json
preen skill disable <skill-id> --agent <agent-csv> --json
preen skill sync [--dry-run] --json
preen skill update [<skill-id> | --all] --json
preen skill remove <skill-id> [--purge] --json
preen skill dir <list|add|enable|disable|remove> ... --json
```

## 3. MCP 服务读写与握手 / Token 探针

```sh
preen mcp list [--reveal] --json
preen mcp show <name> [--reveal] --json
preen mcp add <name> --transport stdio --command npx --args="-y,@upstash/context7-mcp" [--env KEY=VAL] [--agent detected] --json
preen mcp add <name> --transport <http|sse> --url "https://example.com/mcp" [--header "Authorization=Bearer ${env:TOKEN}"] [--agent detected] --json
preen mcp <enable|disable> <name> --agent <agent-csv> --json
preen mcp remove <name> --json
preen doctor [<name>] --timeout-secs 8 --json
```

## 4. 进阶域按需渐进式参考（Progressive Disclosure）

执行以下领域操作前，按需读取同目录下的对应专题参考文件以获取完整 Schema 与契约细节：

- **确定性阶段门禁 DAG 工作流（`preen flow`）**：见 [references/workflows-dag.md](./references/workflows-dag.md)
  - 速查：`preen flow <list|show|set|enable|disable|remove|start|status|prompt|next> ... --json`（纯旁路协议：宿主执行 Agent；支持 `--artifact-dir`、`transitions`、SHA-256 防篡改锁定与 `.attempt-N` 打回归档）。
- **供应商额度池、429 冷却避让与角色路由（`preen provider|quota|route`）**：见 [references/routing-and-quota.md](./references/routing-and-quota.md)
  - 速查：`preen route pick --role <fast|design|code|review> --json`（返回 `binary_path` 与 Agent 全局 `launch_args`，宿主按独立 argv 项传入并保留权限边界）、`preen route set-agent-args --agent kimi-cli --args-json '["--auto"]' --json`（`get-agent-args` 只读查询，`'[]'` 清除，跨角色与固定阶段生效）、`preen quota status --json`、`preen quota cooldown --model <id> --for 30m --json`。
- **22 款 AI Agent 安装盘点、卸载预览与缓存瘦身（`preen agent`）**：见 [references/agent-lifecycle.md](./references/agent-lifecycle.md)
  - 速查：`preen agent list [--fast | --all | --residual] --json`、`preen agent clean <id> [--include-sessions] --dry-run --json`。
