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

# 在目标工作区启动、查询、无头执行与推进工作流实例（状态位于 <cwd>/.preen/flow/<slug>/state.json）
preen flow start <workflow-id> --slug <short-kebab-slug> --task "<任务描述>" [--cwd <repo-dir>] --json
preen flow status <slug> [--cwd <repo-dir>] --json
preen flow step-run <slug> [--cwd <repo-dir>] --json
preen flow next <slug> [--cwd <repo-dir>] --json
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
      "require_approval": true,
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

## 3. 状态机推进红线

- `status == "blocked_gate"`：阅读 `blocker` 字段，补齐缺失的 `expected_outputs`、恢复被误改的上游锁定契约文件，或修复导致 `check_command` 失败并触发 `on_fail_goto` 打回的缺陷。
- `status == "awaiting_approval"`：向用户展示当前阶段产物并停下等待人类在独立交互式终端执行 `preen flow approve <slug>` 或在 Preen 桌面端点击「批准当前阶段」；**CLI 内置非 AI 子进程与交互式 TTY 校验，严禁 AI 尝试代签审批**。
