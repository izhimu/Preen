# Preen 系统架构与设计文档

## 1. 定位与边界

本地 AI 编程客户端（Claude Code、Codex CLI、Gemini CLI、Cursor 等）普遍依赖两类本地扩展：**Skills**（以 `SKILL.md` 为核心的指令与脚本目录）与 **MCP Servers**（通过 `stdio` 或 `HTTP/SSE` 暴露工具的服务）。

**Preen** 专注于解决这两类本地资产的集中管理问题，保持极简清晰的职责边界：

1. **只管 Skills 与 MCP**：不引入复杂的场景编排（Profiles）或独立同步工作流，所有针对各 Agent 的启用/停用开关直接内聚在每个 Skill 与 MCP 服务的管理面板中，**拨动开关即刻生效**。
2. **零流量代理（Zero Runtime Proxy）**：Preen 直接维护宿主 Agent 原生识别的技能软链与配置文件，运行时**不拦截、不中转** MCP 通信流量，关闭 Preen 界面不影响任何 Agent 正常工作。
3. **非破坏性原位更新（Non-Destructive In-Place Apply）**：开启或关闭某个 Agent 上的 MCP 条目时，仅原位增删由 Preen 托管的键名，完整保留宿主配置文件中的其他手写参数、登录态、未纳管 MCP 条目与注释。

## 2. 模块分层

工程采用与系列项目一致的 Rust **Edition 2024** 单包结构（`#![forbid(unsafe_code)]`），默认开启 `gui` 特性，支持 `--no-default-features` 编译纯命令行版本。

```text
Preen
├── src/main.rs                 # 启动引导（Win32 控制台适配 + preen::cli::run()）
├── src/cli/                    # clap 命令行入口（桌面启动、scan、skill、mcp、doctor）
├── src/core/
│   ├── model.rs                # SkillEntry、McpServerEntry、AgentId 领域模型
│   ├── registry.rs             # preen.toml 主配置与 state.json 托管账本读写
│   ├── skill_store.rs          # SKILL.md Frontmatter 校验、本地/Git 导入、软链与复制执行器
│   ├── apply.rs                # 开关切换时的即时原位写入、软链增删与自动备份
│   └── mcp_probe.rs            # 按需 MCP 握手探测（initialize + tools/list）与 Token 估算
├── src/adapters/               # 各宿主 Agent 适配器（AgentAdapter Trait 实现）
│   ├── mod.rs
│   ├── claude_code.rs          # ~/.claude.json、~/.claude/skills/
│   ├── codex.rs                # ~/.codex/config.toml (toml_edit 无损编辑)、~/.codex/skills/
│   ├── gemini_cli.rs           # ~/.gemini/settings.json、~/.gemini/skills/
│   └── cursor.rs               # ~/.cursor/mcp.json、~/.cursor/skills/
├── src/secret/                 # 环境变量占位引用（${env:VAR}）与界面密码掩码
├── src/platform/               # 跨平台配置路径、原子文件替换、单实例锁、桌面快捷方式
├── src/update/                 # GitHub Releases 版本检查与自更新控制器
└── src/gui/                    # #[cfg(feature = "gui")] 基于 perch-ui (GPUI) 的桌面界面
    ├── shell.rs                # 无边框窗口外壳、合成器模糊探测、左侧通高导航与顶栏
    ├── state.rs                # 响应式视图状态与异步握手探测任务
    ├── theme.rs                # Preen 专属紫晶（Amethyst）默认主题注册与领域辅色
    └── views/                  # Overview、Skills、MCP Servers、Settings 四大视图
```

## 3. 本地存储布局与配置模型

### 3.1 目录结构

遵循各操作系统标准规范（以 Linux 为例）：

```text
~/.config/preen/
├── preen.toml                  # 声明式主配置（已纳管的 Skills、MCP 服务及各 Agent 启用列表）
└── ui.toml                     # 窗口尺寸、当前主题 ID、缩放比例等界面偏好

~/.local/share/preen/
├── skills/                     # 统一技能仓库（每个子目录包含 SKILL.md 及附属资源）
│   ├── rust-gpui-craft/
│   └── sql-query-audit/
├── state.json                  # 托管账本：记录已写入各 Agent 的键名与软链路径，防止误删非托管项
└── backups/                    # 修改宿主配置文件前自动保留的最近滚动备份（用于异常恢复）
```

### 3.2 注册表示例（`preen.toml`）

结构扁平直观，每个资产直接声明当前启用的 `agents` 列表：

```toml
version = 1

[skills.rust-gpui-craft]
source = { kind = "local", path = "skills/rust-gpui-craft" }
agents = ["claude-code", "codex", "gemini-cli", "cursor"]
tags = ["rust", "gpui"]

[skills.webapp-e2e-runner]
source = { kind = "git", repo = "https://github.com/anthropics/skills.git", subpath = "webapp-testing" }
agents = ["claude-code", "gemini-cli"]

[mcp_servers.waldo]
transport = "http"
url = "http://127.0.0.1:8787/mcp"
headers = { Authorization = "Bearer ${env:WALDO_MCP_TOKEN}" }
agents = ["claude-code", "codex", "gemini-cli", "cursor"]

[mcp_servers.postgres-local]
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-postgres", "postgresql://localhost/dev"]
env = { PGCONNECT_TIMEOUT = "5" }
agents = ["claude-code"]
```

## 4. 即时启停与无损写入机制

由于不设独立的“同步确认页”，用户在 `Skills` 或 `MCP 服务` 界面点击某个 Agent 的开关（或修改 MCP 参数保存）时，`core::apply` 会立即对该 Agent 执行轻量原子更新：

1. **托管账本隔离（Ownership Ledger）**：
   - `state.json` 记录每个 Agent 配置文件中由 Preen 写入的 MCP 键名与技能目录名。
   - 关闭某个 MCP 开关时，仅移除宿主配置中的该键；宿主配置中用户自己手写的其他 MCP 服务在扫描时标记为“外部未纳管”，用户可选择一键导入收编，未收编前 Preen 绝不触碰。
2. **格式保真编辑（Format-Preserving AST）**：
   - TOML 配置（如 Codex `~/.codex/config.toml`）通过 `toml_edit` 原位更新 `[mcp_servers.<name>]`，完整保留注释、空行与字段顺序。
   - JSON 配置（如 Claude Code、Gemini CLI、Cursor）解析为保序 `serde_json::Map`，仅就地修改 `mcpServers` 子对象中的目标键。
3. **软链优先与跨平台回退**：
   - 启用 Skill 时，Linux / macOS 默认在目标 Agent 的 `skills/` 目录下创建指向 `~/.local/share/preen/skills/<name>` 的符号链接；停用时仅删除该符号链接。
   - Windows 环境下优先尝试目录联接（Junction / Symlink），无权限时自动回退为原子目录复制。
4. **写前滚动备份与原子替换**：
   - 每次修改宿主配置文件前，自动在 `backups/<agent>/` 保留最近 N 份原文件快照，并通过同目录临时文件 + `fsync` + 原子 `rename` 落盘，防止写入中断损坏宿主配置。

## 5. 按需 MCP 握手探测与 Token 估算

`mcp_probe` 仅在用户点击“握手探测”或运行 `preen doctor` 时按需执行（零后台轮询）：

- **协议握手校验**：对 `stdio` 服务拉起带超时保护（默认 8 秒）的临时子进程，完成 JSON-RPC `initialize` 与 `tools/list` 后立即回收；对 `HTTP/SSE` 端点执行标准握手与连通耗时测量。
- **上下文 Token 估算**：统计返回的 `tools` 数量及 `description` + `inputSchema` 字节体积，估算该服务常驻占用系统提示词的 Token 量，直观呈现在 MCP 详情与 Agent 汇总卡片上。

## 6. 安全边界

- **敏感字段脱敏**：支持 `${env:VAR}` 引用环境变量；UI 中涉及 Token、密钥与请求头的值默认采用 `perch_ui::input::TextInput` 密码遮罩显示，支持按需显隐。
- **路径安全校验**：导入技能目录或创建软链时严格校验名称合法性，拒绝 `..` 路径穿越或越界删除非软链的未知用户目录。
