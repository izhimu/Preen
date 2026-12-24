# Preen 确定性阶段门禁 DAG 工作流（`preen flow`）

## 1. 工作流查询、编译分发与生命周期

```sh
# 列出工作流摘要或读取单条工作流的完整阶段 DAG 定义
preen flow list --json
preen flow show <workflow-id> --json

# 按客户端单独启停或卸载工作流触发器（/flow-<id> 或 $flow-<id>）
preen flow enable <workflow-id> --agent detected --json
preen flow disable <workflow-id> --agent <agent-csv> --json
preen flow remove <workflow-id> --json

# 在状态工作区启动、查询、生成提示词与推进实例；宿主自行执行 Agent
preen flow start <workflow-id> --slug <short-kebab-slug> --task "<任务描述>" [--cwd <repo-dir>] [--artifact-dir <host-worktree>] --json
preen flow status <slug> [--cwd <repo-dir>] [--artifact-dir <host-worktree>] [--write-prompt] --json
preen flow prompt <slug> [--cwd <repo-dir>] [--artifact-dir <host-worktree>] [--write] --json
preen flow next <slug> [--cwd <repo-dir>] [--artifact-dir <host-worktree>] [--skip-checks] --json
```

## 2. 通过结构化 JSON / TOML 创建或更新 DAG 工作流（`flow set`）

- `stage.kind` 可选：`"triage"` | `"interactive"` | `"task"` | `"verify"`
- `check_command` 中**严禁拼接 `{{task}}`**，如需读取任务原文请读取环境变量 `$PREEN_FLOW_TASK`。
- **条件分支跳步（`transitions` / `next_stage`）**：可按阶段产物文件内容正则/锚点匹配（如 `^COMPLEXITY:\s*S$`）动态跳往目标阶段（如跳过重型 `plan` 直达 `implement`），未命中时回退至 `next_stage` 或线性下一阶段。
- **契约防篡改与打回归档**：已通过门禁的上游阶段 `outputs`（如 `01-design.md`、`verify.sh`）会被记录 SHA-256 摘要，下游阶段若未声明同名 `outputs` 严禁删改；`verify` 触发 `on_fail_goto` 回跳时，回跳区间旧产物自动重命名为 `<file>.attempt-<N>` 供修复阶段审阅。

```sh
cat <<'EOF' | preen flow set --stdin --agent detected --json
{
  "id": "feature-delivery",
  "name": "特性研发门禁流水线",
  "description": "分级分流 -> 规格对齐 -> TDD 实现 -> 实证验证回环",
  "tags": ["sop", "dev"],
  "stages": [
    {
      "id": "triage",
      "title": "复杂度分流与基线探针",
      "kind": "triage",
      "role": "fast",
      "instruction": "只读勘察任务 {{task}}，向 .preen/flow/{{slug}}/00-triage.md 输出 COMPLEXITY: S|M|L，并生成 POSIX 校验脚本 .preen/flow/{{slug}}/verify.sh",
      "outputs": [".preen/flow/{{slug}}/00-triage.md", ".preen/flow/{{slug}}/verify.sh"]
    },
    {
      "id": "spec",
      "title": "设计规格对齐",
      "kind": "interactive",
      "instruction": "与用户确认边界与验收标准后写入 .preen/flow/{{slug}}/01-design.md",
      "inputs": [".preen/flow/{{slug}}/00-triage.md"],
      "outputs": [".preen/flow/{{slug}}/01-design.md"],
      "transitions": [
        {
          "match_file": ".preen/flow/{{slug}}/00-triage.md",
          "match_pattern": "^COMPLEXITY:\\s*S$",
          "goto": "implement"
        }
      ]
    },
    {
      "id": "plan",
      "title": "原子拆解（仅 M/L 执行）",
      "kind": "task",
      "role": "design",
      "instruction": "拆解原子步骤至 .preen/flow/{{slug}}/02-plan.md 并按需细化 .preen/flow/{{slug}}/verify.sh",
      "inputs": [".preen/flow/{{slug}}/01-design.md"],
      "outputs": [".preen/flow/{{slug}}/02-plan.md", ".preen/flow/{{slug}}/verify.sh"]
    },
    {
      "id": "implement",
      "title": "TDD 编码实现",
      "kind": "task",
      "role": "code",
      "instruction": "按规格完成 TDD 实现并将验证记录写入 .preen/flow/{{slug}}/03-impl.md",
      "inputs": [".preen/flow/{{slug}}/01-design.md"],
      "outputs": [".preen/flow/{{slug}}/03-impl.md"],
      "worktree_isolation": false
    },
    {
      "id": "verify",
      "title": "实证测试门禁",
      "kind": "verify",
      "role": "review",
      "instruction": "独立审查并写入 .preen/flow/{{slug}}/04-verify.md（末尾独占一行 VERDICT: PASS 或 VERDICT: FAIL）",
      "inputs": [".preen/flow/{{slug}}/01-design.md", ".preen/flow/{{slug}}/03-impl.md"],
      "outputs": [".preen/flow/{{slug}}/04-verify.md"],
      "check_command": "grep -Eq '^VERDICT:[[:space:]]*PASS[[:space:]]*$' .preen/flow/{{slug}}/04-verify.md && sh -eu .preen/flow/{{slug}}/verify.sh",
      "on_fail_goto": "implement",
      "max_retries": 3
    }
  ]
}
EOF
```

## 3. 纯旁路执行协议与状态机推进红线

- Preen 只管理工作流定义、路由、提示词、状态和确定性门禁，**不会启动 AI Agent 子进程，也不会创建终端或 Git worktree**。
- `execution_mode == "host-interactive"`：当前宿主会话直接执行并写入 `expected_outputs`。
- `execution_mode == "external-dispatch"`：宿主按 `resolved_route` 自行委派并读取 `prompt_file`；缺失时运行 `preen flow prompt <slug> --write --json`。输入不存在或为空时明确报错，不生成残缺提示词。
- `--artifact-dir` 指向宿主创建的外部 worktree；`state.json`、`.state.lock` 和 `prompt-<stage>.md` 始终留在 `--cwd/.preen/flow/<slug>/`，所有输入、输出、分支和检查命令均相对于产物目录。
- `worktree_isolation = true` 只是交给宿主的隔离请求。宿主必须在后续命令中重复传入同一个 `--artifact-dir`。
- 遇到 HTTP 429 时执行 `preen quota cooldown --model <id> --for 30m --json`（或 `--provider <id>`），重新查询状态；`resolved_route.cooled == true` 表示选中了冷却兜底，禁止重试自旋。
- `next --skip-checks` 只跳过 `check_command`，供已由外部 CI/宿主完成验证的流程；输入、输出与 SHA-256 门禁仍然执行，并在 `state.json` 的 `checks_skipped_stages` 与 dispatch 中留下显式审计记录。
- `check_command` 是具有产物目录写权限的可信本地确定性命令，不是安全沙箱；引入前必须审查。命令结束后 Preen 会再次验证输出存在且 SHA-256 未变化。
- `status == "blocked_gate"`：阅读 `blocker`，补齐缺失的 `expected_outputs`、恢复被误改的上游锁定契约文件，或修复导致 `check_command` 失败的缺陷。`route_error` 单独报告选路失败。
- 打回通知位于 `status_reason`，当前阶段可继续执行；`.attempt-N` 同时归档旧产物和旧提示词。
