# Preen 本机 AI Agent 安装盘点、卸载预览与缓存瘦身（21 款）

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
