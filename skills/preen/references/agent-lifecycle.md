# Preen 本机 AI Agent 安装盘点、卸载预览与缓存瘦身（22 款）

注意：Preen **不检查或执行第三方 AI Agent 的版本升级**，仅负责安装盘点、安全卸载与存储瘦身。

## 1. 盘点本机 Agent 可执行文件、渠道与存储占用

```sh
# 快速盘点（--fast 跳过递归目录体积计算与 --version 子进程探针，毫秒级返回）
preen agent list --fast --json

# 完整盘点（--all 含未安装项；--residual 仅筛选二进制已卸载但残留缓存/配置的项）
preen agent list [--all | --residual] --json

# 查看单款受管 Agent 的可执行路径、包管理渠道（npm/bun/brew/cargo/独立包）与分类目录明细
preen agent info <managed-agent-id> --json
```

## 2. 卸载预览与安全缓存瘦身

- **安全边界**：默认仅清理缓存与日志，完整保留登录态、核心配置与 Preen 技能仓库软链；对 VS Code、Cursor、Windsurf、Zed 等共享桌面 IDE 禁止整根重置用户编辑器目录（仅限定插件级 AI 附属状态）。
- **破坏性参数红线**：始终先用 `--dry-run` 预览；未经用户明确指令，**严禁**移除 `--dry-run` 执行真实卸载或附加 `--full-reset`。

```sh
# 预览卸载计划（可选 --full-reset 仅限独立 CLI 工具彻底重置时由用户明确授权使用）
preen agent uninstall <managed-agent-id> --dry-run --json

# 预览缓存与日志瘦身（--include-sessions 可选一并清理历史会话库）
preen agent clean <managed-agent-id> [--include-sessions] --dry-run --json
```

## 3. `kimi-cli`（Kimi Code CLI 2.11.1）说明

- **标识符与别名**：标准 ID `kimi-cli`，别名 `kimi`、`kimi-code`、`kimi-code-cli`。
- **官方包与安装渠道**：支持原生二进制 `~/.kimi-code/bin/kimi` 与 npm 包 [`@moonshot-ai/kimi-code`](https://www.npmjs.com/package/@moonshot-ai/kimi-code)。
- **数据目录与配置**：`KIMI_CODE_HOME` 默认 `~/.kimi-code`；包含 `mcp.json`（支持 `stdio` / `http` / `sse`）与 `skills/`。
- **卸载与清理边界**：默认缓存瘦身仅清理缓存、日志与遥测等可再生目录，保留登录态、核心配置、`skills/` 软链及原生 `~/.kimi-code/bin/`；卸载预览按实际渠道区分（npm 为 `@moonshot-ai/kimi-code`，原生仅目标二进制 `~/.kimi-code/bin/kimi`）。
