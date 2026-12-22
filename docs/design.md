# Preen 系统架构与设计文档

## 1. 定位与架构原则

本地多 AI 编程工具生态（16 款主流配置宿主 + 21 款 CLI/IDE Agent）存在技能目录分散、MCP 配置异构、缓存膨胀以及多模型限流切换困难等问题。**Preen** 以四大工程原则保持轻量与高可靠：

1. **零流量代理与零后台守护进程（Zero Proxy & Zero Daemon）**：Preen 直接维护标准 `~/.agents/skills`、`~/.agents/workflows` 与各宿主原生配置文件，通过跨进程文件锁（`File::lock`）与**读时自动解锁（Read-Time Auto-Unlock）**维护动态额度账本，不驻留后台数据库或网络代理，关闭 Preen 不影响任何客户端运行。
2. **非破坏性原位合并（Lossless In-Place Mutation）**：
   - TOML（Codex `~/.codex/config.toml`）基于 `toml_edit` 原位更新，完整保留注释、空行、未知扩展字段及用户显式 `untrusted` 项目安全策略。
   - JSON / JSONC（Zed `settings.json`、VS Code `mcp.json`、OpenCode `opencode.jsonc`、Claude Code 等）支持顶层键精准切片写回与每服务对象原位合并，保留全文件手写 `//` / `/* */` 注释与扩展属性（`autoApprove`、`timeout`、`inputs` 等）。
3. **严格托管账本与软链边界保护（Ownership Ledger & Symlink Safety）**：`state.json` v2 精确追踪每一项由 Preen 挂载的 Skill（`Universal` 或单客户端）、MCP 键与已编译工作流触发器；清理或重置 Agent 数据时严守不跟随软链（`no-follow`）与共享目录隔离（如 `~/.gemini` 内 Gemini CLI 与 Antigravity 共居隔离）。
4. **渲染帧零磁盘 I/O（Zero Render-Frame I/O）**：GPUI 桌面端所有扫描、Git 拉取、额度探测与同步均运行在后台执行器，辅以 4 秒轻量 `mtime` 指纹监听自动感知外部终端变更。

## 2. 模块分层

工程采用 Rust **Edition 2024** 单包结构（非 Windows 平台 `#![forbid(unsafe_code)]`，Windows 仅限受控 Win32 窗口/托盘消息泵），默认开启 `gui` 特性，支持 `--no-default-features` 构建纯命令行版本。

```text
Preen
├── src/main.rs                     # 启动引导（Win32 控制台适配 + preen::cli::run()）
├── src/i18n.rs                     # 中/英双语词典与全局实时语言切换（零中文残留校验）
├── src/cli/                        # clap 全量 --json 命令行（scan/auto/skill/mcp/agent/provider/quota/route/flow/backup/doctor/update）
│   ├── mod.rs
│   ├── agent_cmd.rs                # 21 款 Agent 盘点、卸载与瘦身重置命令
│   └── flow_cmd.rs                 # 供应商额度账本、确定性角色路由与 Stage DAG 工作流命令
├── src/core/
│   ├── model.rs                    # 16 AgentId 能力矩阵、Skill/MCP/漂移与自动配置计划模型
│   ├── registry.rs                 # preen.toml 与 state.json v2 跨进程加锁读写（.preen-registry.lock）
│   ├── skill_store.rs              # 三层容错 SKILL.md 解析、Git 协议白名单+超时浅克隆、SHA-256 内容哈希
│   ├── skill_catalog.rs            # 标准 ~/.agents/skills 与自定义 [[skill_sources]] 聚合目录
│   ├── skill_sync.rs               # 原位纳管（Adopt）、漂移检测与非破坏性挂载修复
│   ├── apply.rs                    # 干跑计划（plan_auto_configure）、冲突策略与跨端即时应用引擎
│   ├── mcp_probe.rs                # 按需 Stdio / Streamable HTTP / Legacy SSE 握手与 Schema Token 估算
│   ├── agent_manager.rs            # 21 款 Agent 跨渠道二进制（PATH/bun/npm/fnm/brew/uv/winget）与存储扫描
│   ├── agent_lifecycle.rs          # 渠道感知卸载与 SafeSlim / FullReset 软链安全清理
│   ├── provider_quota.rs           # 供应商窗口模型、quota.json 文件锁 + 读时自动解锁、确定性角色路由器
│   └── workflow.rs                 # Stage DAG 状态机（产物/测试/审批三道门禁）、Codex 版本自适应执行器与跨端转译器
├── src/adapters/                   # 16 主流客户端无损适配器（Claude Code, Codex, Gemini CLI, OMP, Pi, Antigravity, Cursor,
│                                   #   Windsurf, OpenCode, Cline, Roo Code, VS Code Copilot, Zed, Claude Desktop, Trae, Kiro）
├── src/secret/                     # ${env:VAR} 跨客户端占位符双向转译、探测展开与敏感凭据遮罩
├── src/platform/                   # 跨平台路径、同目录原子写+滚动备份、软链/NTFS Junction、0600 Token 认证单实例锁、带超时进程执行器
├── src/update/                     # Linux / macOS / Windows 全平台 GitHub Releases 检查、SHA-256/CRC-32/codesign 校验与原子自更新重启握手
└── src/gui/                        # #[cfg(feature = "gui")] 基于 perch-ui (GPUI 0.3) 的紫晶桌面工作台
    ├── mod.rs / shell.rs / tray.rs # 跨平台无边框壳层、Linux ksni + Win/macOS 原生常驻系统托盘与隐藏态指纹巡检
    ├── state.rs / theme.rs         # Preen Amethyst 紫晶深浅色 + 8 套 IDE 主题（WCAG 校验）与全状态缓存
    └── views/                      # Overview、Skills、MCP、Agents、Providers、Workflows 六大主视图 + 命令面板 + 920×640 设置工作台
```

## 3. 本地存储布局与并发账本

遵循各操作系统标准规范（同时提供 `~/.agents/` 跨工具开放标准目录）：

```text
~/.agents/
├── skills/                         # 跨客户端通用标准技能仓库（Universal Skills Store）
│   ├── preen/SKILL.md              # 按需安装的官方内置 Preen CLI 自省技能（preen skill install-self）
│   ├── preen-routing-policy/       # 按需同步的全局确定性角色路由守则技能
│   └── <skill-id>/SKILL.md
└── workflows/                      # 跨客户端阶段门禁工作流定义（零硬编码预设，后台自动持久化）
    └── <workflow-id>.toml

~/.config/preen/                    # Windows: %APPDATA%\preen
├── preen.toml                      # 声明式主配置（skill_sources, skills, mcp_servers, providers, models, routing, workflows）
└── ui.toml                         # 主题、语言、缩放、窗口尺寸与关闭/托盘驻留偏好

~/.local/share/preen/               # Windows: %LOCALAPPDATA%\preen
├── state.json                      # v2 托管账本（skill_mounts, managed_mcps, managed_workflows）
├── quota.json                      # 动态供应商余量、重置时间戳与供应商/单模型独立冷却账本
├── .preen-registry.lock            # 保护 preen.toml + state.json 跨进程并发读改写的排他文件锁
├── .preen-quota.lock               # 保护 quota.json 跨进程并发上报与自愈冷却的排他文件锁
├── .preen-gui.lock / .wake         # 单实例文件锁与 0600 权限 128-bit 随机令牌回环唤醒端点
└── backups/                        # 按客户端与多宿主隔离的写前滚动配置快照及 Agent 重置前配置备份
```

## 4. 关键子系统机制

### 4.1 确定性角色路由与零守护进程额度自愈（`provider_quota`）

- **三级选举流水线**：`resolve_role_route` 按 `(1) 角色显式候选梯队 -> (2) 匹配角色标签的模型池动态评分 -> (3) 本机已安装 CLI 兜底` 选出唯一胜出 `(Agent, Model)`，结合低额避让（`-25`）与窗口重置前高余量优先消耗奖励（Burn-urgency `+8`）。
- **单模型 vs 供应商独立冷却**：单个旗舰模型触发 HTTP 429 仅冻结该模型 ID，不影响同一订阅下的轻量或备用模型；下次读取 `quota.json` 时若 `cooldown_until <= now` 或滚动窗口 `reset_at <= now`，`unlock_expired_at` 自动解锁恢复。

### 4.2 确定性阶段门禁工作流与安全边界（`workflow`）

- **项目级状态机（`.preen/flow/<slug>/state.json` + `.state.lock`）**：每次调用 `preen flow next <slug>` 依次强制执行三道确定性门禁：
  1. **产物契约门禁**：所有声明的 `outputs` 必须位于工作区相对路径内（严禁 `..` 越界或未校验的 `{{task}}` 路径拼接）且文件非空；
  2. **测试命令门禁**：带超时保护执行 `check_command`（自由文本任务通过 `$PREEN_FLOW_TASK` 环境变量安全传入，杜绝 Shell 命令注入），非零退出码按 `on_fail_goto` 与 `max_retries` 自动打回开发阶段闭环修复；
  3. **人工审批门禁**：`require_approval = true` 阶段必须经 `preen flow approve <slug>` 显式签字后方可推进。
- **跨端原生转译**：同一套 `.toml` 工作流按目标客户端生态编译为 Claude `.js`、Kiro `.workflow.yaml`、Gemini CLI `.toml`、OpenCode/Cursor/Windsurf/Cline/Roo/Trae `.md` 命令或手动触发型 `SKILL.md`（`disable-model-invocation: true`），所有生成产物哈希记录于 `managed_workflows` 账本，卸载时干净移除。
