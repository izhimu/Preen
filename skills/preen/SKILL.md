---
name: preen
description: 在 Preen 中通过结构化 CLI 数据接口统一管理本地 16 款 AI 客户端的 Skills 与 MCP 服务、21 款 Agent 安装盘点与缓存瘦身、供应商实时额度/429 冷却避让、语义角色选路与确定性阶段门禁 DAG 工作流。用户要求查看/创建/启停/迁入 Skills 或 MCP、排查 MCP 握手与 Token 占用、盘点或清理本机 AI Agent、上报或查询供应商额度与冷却、按角色选出最优可用 Agent/模型，或直接通过数据创建与推进多阶段工作流时使用。
tags:
  - preen
  - skills
  - mcp
  - agents
  - routing
  - workflow
---

# Preen 本地 AI 资产、额度路由与阶段工作流管理

`preen` 是无后台守护进程（Zero-Daemon）的跨平台本地 AI 资产与编排工具，所有子命令均支持 `--json` 结构化输出，内部通过跨进程排他文件锁与桌面端并发读写安全协同。

## 核心操作契约与精确标识符字典

- **纯结构化数据交互**：始终附加 `--json` 解析输出；创建或修改 Skill、MCP、供应商、路由与多阶段工作流时，直接通过 CLI 参数或 `--stdin` / `--data` 传入结构化数据，**禁止绕过 CLI 直接手改或删除底层 `preen.toml` 及工作流存储目录文件**。
- **安全与审批红线**：Preen 仅增删自己纳管的符号链接与配置键（保留宿主 JSONC/TOML 注释与非托管项）。未经用户明确指令，**严禁**传入 `--purge`、`--full-reset` 等破坏性参数；工作流遇到 `awaiting_approval`（人工审批门禁）时必须停下交由用户确认，**严禁 AI 自行调用审批命令绕过卡点**。
- **16 款配置同步客户端 ID（用于 `--agent` 参数）**：
  - **支持 Skills + MCP（14 款）**：`claude-code`（简写 `claude`）、`codex`、`gemini-cli`（简写 `gemini`）、`omp`（别名 `oh-my-pi`）、`pi`（别名 `pi-coding-agent`）、`antigravity`、`cursor`、`windsurf`、`opencode`、`vscode-copilot`（简写 `vscode`）、`cline`、`roo-code`（简写 `roo`）、`kiro`、`trae`
  - **仅支持 MCP（2 款）**：`zed`、`claude-desktop`
  - **批量通配符**：`detected`（全部本机已检出客户端）、`universal`（仅限 Skill，挂载至 `~/.agents/skills`）、`all`
- **21 款受管 Agent ID（用于 `agent`、`provider --agents`、`route add-candidate --agent`、工作流 `pinned_agent`）**：
  `claude-code`、`codex`、`gemini-cli`、`opencode`、`pi`、`omp`、`openclaw`、`qwen-code`、`goose`、`aider`、`droid`、`amp`、`crush`、`kiro-cli`、`antigravity`、`cursor`、`windsurf`、`claude-desktop`、`trae`、`zed`、`vscode`

## 1. 客户端扫描、一键同步与快照回滚

```sh
# 扫描本机 16 款客户端检出状态、未纳管项与配置漂移
preen scan --verbose --json

# 预览或执行无损自动导入与漂移修复（--on-conflict 可选 skip|rename|prefer-preen|prefer-agent）
preen auto --dry-run --json
preen auto [--distribute] [--agent detected] [--on-conflict skip] --json

# 查看或回滚指定客户端最近一次写前备份快照
preen backup list --json
preen backup restore <agent-id> --json
```

## 2. Skills 统一技能仓库读写（标准库 `~/.agents/skills`）

```sh
# 列出技能（--all 含外部未纳管、--external 仅未纳管、--drifted 仅挂载漂移）或读取单个技能完整正文与文件清单
preen skill list --all --json
preen skill show <skill-id> --json

# 直接通过标准输入（或 --body）写入完整 Markdown 指令正文创建新技能，并可选立即挂载
cat <<'EOF' | preen skill new <skill-id> --description "<一句话触发场景与职责>" --tags tag1,tag2 --stdin --agent detected,universal --json
# 技能标题
具体执行步骤与约束...
EOF

# 拉取 Git / GitHub 子目录技能或导入已有技能目录
preen skill import <github-tree-url-or-local-dir> [--id <slug>] [--agent detected,universal] --json

# 非破坏原位纳管外部已发现技能（默认原位链接；--copy 复制入库）及外链固化迁入标准目录
preen skill adopt <skill-id-or-dir> [--copy] [--agent detected,universal] --json
preen skill consolidate <skill-id> --json
preen skill consolidate --all --json

# 按客户端启停、修复挂载漂移、拉取远程 Git 更新或卸载移除
preen skill enable <skill-id> --agent detected,universal --json
preen skill disable <skill-id> --agent <agent-csv> --json
preen skill sync [--dry-run] --json
preen skill update [--all | <skill-id>] --json
preen skill remove <skill-id> [--purge] --json

# 管理自定义外部扫描目录与项目工作区
preen skill dir list --json
preen skill dir add <dir-path> [--kind directory|project] [--recursive] --json
preen skill dir enable <source-id> --json
preen skill dir disable <source-id> --json
preen skill dir remove <source-id> --json
```

## 3. MCP 服务读写与握手 / Token 探针

```sh
# 列出全部已纳管 MCP 服务，或读取单个服务的完整结构化配置（默认自动掩码敏感原值）
preen mcp list --json
preen mcp show <name> --json

# 直接通过结构化参数创建或更新 Stdio / HTTP / SSE MCP 服务
preen mcp add <name> --transport stdio --command npx --args="-y,@upstash/context7-mcp" [--env KEY=VAL] [--agent detected] --json
preen mcp add <name> --transport <http|sse> --url "https://example.com/mcp" [--header "Authorization=Bearer ${env:TOKEN}"] [--agent detected] --json

# 按客户端无损启停或移除托管 MCP 服务
preen mcp enable <name> --agent detected --json
preen mcp disable <name> --agent <agent-csv> --json
preen mcp remove <name> --json

# 探测 MCP 实时握手延迟、工具清单与系统提示词 Schema Token 开销
preen doctor [<name>] --timeout-secs 8 --json
```

## 4. 本机 AI Agent 盘点、卸载预览与缓存瘦身（21 款）

注意：Preen 不检查或执行第三方 AI Agent 的版本升级，仅负责安装盘点、卸载与存储瘦身。

```sh
# 盘点本机 Agent 可执行文件、安装渠道（npm/bun/brew/cargo/独立包）、本机版本与目录体积
preen agent list [--all | --residual] [--fast] --json
preen agent info <managed-agent-id> --json

# 预览卸载或安全瘦身缓存与日志（默认保留登录态与核心配置；--include-sessions 一并清理会话库）
preen agent uninstall <managed-agent-id> --dry-run --json
preen agent clean <managed-agent-id> [--include-sessions] --dry-run --json
```

## 5. AI 供应商额度池、429 冷却避让与确定性角色路由

零硬编码预设，按需通过结构化命令配置供应商、模型权重与语义路由角色（如 `fast`、`design`、`code`、`review`）：

```sh
# 供应商与关联模型管理
preen provider list --json
preen provider add <provider-id> --name "<Name>" --window <rolling|monthly|payg> --hours 5 --agents codex,omp,opencode --json
preen provider add-model <model-id> --provider <provider-id> --roles fast,code --priority 90 --agents codex --json
preen provider remove-model <model-id> --json
preen provider remove <provider-id> --json

# 实时额度查询、单条/批量 JSON 上报、单模型或供应商 429 冷却与解除
preen quota status --json
preen quota report <provider-id> --remaining 75% --resets-in 4h --json
echo '{"openai-pro":{"remaining_pct":80,"level":"healthy"}}' | preen quota import --stdin --json
preen quota cooldown --model <model-id> --for 30m --reason "429 rate limit" --json
preen quota cooldown --provider <provider-id> --for 1h --reason "quota exhausted" --json
preen quota clear <model-or-provider-id> --json
preen quota refresh [<provider-id>] --json

# 语义角色梯队管理与实时最优候选裁决（自动跳过未安装客户端与冷却项）
preen route list --json
preen route set-role <role-id> --description "<职责说明>" --intents keyword1,keyword2 --json
preen route remove-role <role-id> --json
preen route add-candidate <role-id> --agent codex [--model <model-id>] [--provider <provider-id>] --json
preen route remove-candidate <role-id> --index <1-based> --json
preen route pick --role <role-id> --json
preen route backend <direct-cli|host-native|custom-bridge> [--template "<cmd>"] --json
preen route sync-skill --json
```

## 6. 确定性阶段门禁 DAG 工作流（纯结构化数据创建与推进）

```sh
# 列出工作流摘要或读取单条工作流的完整阶段定义
preen flow list --json
preen flow show <workflow-id> --json

# 直接通过结构化 JSON 数据一步创建或更新多阶段工作流，并自动编译挂载至目标客户端
# stage.kind 可选: "triage" | "interactive" | "task" | "verify"
# check_command 中禁止拼接 {{task}}，如需读取任务文本请使用环境变量 $PREEN_FLOW_TASK
cat <<'EOF' | preen flow set --stdin --agent detected --json
{
  "id": "feature-delivery",
  "name": "特性研发门禁流水线",
  "description": "规格文档 -> 代码实现 -> 测试验证回环",
  "tags": ["sop", "dev"],
  "stages": [
    {
      "id": "spec",
      "title": "编写设计规格",
      "kind": "task",
      "role": "design",
      "instruction": "针对任务 {{task}} 输出技术方案至 .preen/flow/{{slug}}/01-spec.md",
      "outputs": [".preen/flow/{{slug}}/01-spec.md"],
      "require_approval": true
    },
    {
      "id": "implement",
      "title": "编码实现",
      "kind": "task",
      "role": "code",
      "instruction": "依据 .preen/flow/{{slug}}/01-spec.md 完成代码实现与单测",
      "inputs": [".preen/flow/{{slug}}/01-spec.md"],
      "worktree_isolation": false
    },
    {
      "id": "verify",
      "title": "自动化测试门禁",
      "kind": "verify",
      "instruction": "运行测试校验并在失败时自动打回 implement 阶段修复",
      "check_command": "cargo test",
      "on_fail_goto": "implement",
      "max_retries": 3
    }
  ]
}
EOF

# 按客户端单独启停或移除工作流触发器（/flow-<id>）
preen flow enable <workflow-id> --agent detected --json
preen flow disable <workflow-id> --agent <agent-csv> --json
preen flow remove <workflow-id> --json

# 在目标项目工作区启动、查询、无头执行与推进工作流实例（状态位于 <cwd>/.preen/flow/<slug>/state.json）
preen flow start <workflow-id> --slug <short-kebab-slug> --task "<任务描述>" [--cwd <repo-dir>] --json
preen flow status <slug> [--cwd <repo-dir>] --json
preen flow step-run <slug> [--cwd <repo-dir>] --json
preen flow next <slug> [--cwd <repo-dir>] --json
```

推进工作流时严格遵守状态机门禁：
- 若返回 `status == "blocked_gate"`，检查 `blocker` 字段补齐缺失的 `expected_outputs` 文件，或修复导致 `check_command` 失败并触发 `on_fail_goto` 回跳的代码问题；
- 若返回 `status == "awaiting_approval"`，向用户展示当前阶段产出并等待用户在桌面端或终端亲自批准后，再继续调用 `preen flow next`。
