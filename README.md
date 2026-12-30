# <img src="assets/logo.svg" width="32" valign="middle" alt="Preen" /> Preen

[![Rust Edition 2024](https://img.shields.io/badge/Rust-Edition%202024-1d1e2b)](https://www.rust-lang.org/)
[![UI Foundation](https://img.shields.io/badge/GPUI%200.3-perch--ui-5b3cc4)](https://github.com/izhimu/perch-ui)
[![Platforms](https://img.shields.io/badge/Platform-Linux%20%7C%20macOS%20%7C%20Windows-4a5568)](#快速开始)
[![License: MIT](https://img.shields.io/badge/License-MIT-2f7d55)](LICENSE)

面向本地多 AI 编程客户端的 **Skills、MCP 服务、Agent 生命周期、供应商额度池与确定性工作流集中管理工具**。

*Preen* 原意为鸟类梳理羽翼——将散落在各个本地 AI 客户端目录中的技能包、MCP 配置、订阅额度与研发流水线统一收纳，零守护进程、无损原位同步。

## 为什么需要 Preen

同时使用 Claude Code、Codex CLI、Gemini CLI、Kimi Code CLI、Oh My Pi (OMP)、Pi、Antigravity、Cursor、Windsurf、OpenCode、VS Code Copilot、Zed、Cline 等多款 AI 编程工具时，本地工程环境往往面临四个痛点：

- **技能与配置割裂**：同一个 `SKILL.md` 与工作流指令在 `~/.claude`、`~/.codex`、`~/.gemini` 等多处重复拷贝，各客户端 JSON / JSONC / TOML 的 MCP 字段与环境变量语法（`${env:VAR}`、`${VAR}`、`{env:VAR}`、`bearer_token_env_var`）互不兼容。
- **上下文冗余**：所有 MCP 服务常驻全开会占用大量系统提示词 Token，缺少按客户端快速开关与量化评估开销的直观入口。
- **本地 Agent 膨胀与残留**：20+ 款 CLI 与 IDE Agent 散落在 `npm`、`bun`、`Homebrew`、`uv`、`WinGet` 与独立二进制目录中，会话 SQLite 数据库与缓存动辄数 GB，卸载后残留目录仍干扰配置识别。
- **多订阅限流与流程失控**：多平台订阅（ChatGPT Pro、Google AI Pro、Kimi、MiniMax、DeepSeek）遇到 429 限流缺乏轻量热备切换，多阶段研发任务缺少确定性的文档/测试门禁。

Preen 采用**零流量代理、零后台数据库守护进程**的纯粹本地架构：直接维护标准 `~/.agents/skills`、`~/.agents/workflows` 与宿主原生配置文件，关闭 Preen 不影响任何客户端独立运行。

## 六大核心工作台（`Ctrl+1..6` / `⌘1..6`）

1. **总览（Overview）**：紫晶辉光一键同步 Hero 卡、宿主真实安装门控检出、漂移/冲突干跑预览（`Sync Preview`），以及单客户端 `860×620` 双栏标签式（`Skills` / `MCP 服务`）批量配置工作台。
2. **Skills 统一仓库（`~/.agents/skills` & 外部源）**：兼容开放 Agent Skills 标准，内置官方 [`preen` Skill](skills/preen/SKILL.md) 一键安装与同步（`install-self`），支持通用目录（Universal）挂载、自定义外部目录/项目工作区（`[[skill_sources]]`）、非破坏原位纳管（`adopt`）、外链技能一键固化迁入标准库（`consolidate`）、GitHub 子目录拉取更新与跨平台软链/Junction/原子复制。
3. **MCP 服务管理**：统一维护 `stdio`、`Streamable HTTP` 与 `SSE` 服务定义、跨客户端环境变量占位符自动转译、JSON/JSONC 代码片段一键粘贴导入，以及按需握手耗时与 Schema Token 开销探测（`preen doctor`）。
4. **Agents 盘点、卸载与存储清理（22 款 Agent）**：自动扫描 22 款主流 CLI 与桌面 IDE Agent 的多渠道安装路径、本机版本与目录体积占用，提供渠道感知卸载（`uninstall`）、安全缓存瘦身（`SafeSlim`）以及带配置快照与软链防穿透保护的彻底重置（`FullReset`）。
5. **供应商与实时额度池（Providers & Quota）**：**零硬编码预设**，无需后台 Daemon 或 SQLite；基于跨进程文件锁 `quota.json` 与**跨周期读时自动解锁**管理滚动窗口（Rolling）、月度周期与按量 API 池，支持单模型独立 429 冷却（不阻塞同供应商其他模型）、本地探针刷新，以及 GUI 后台无感持久化与 `.toml` 配置包导入/导出。
6. **确定性阶段工作流与角色路由（Workflows & Role Routing）**：
   - **语义角色路由**：零预设按需定义角色（如 `fast` / `design` / `code` / `review`）与候选降级梯队，结合本机已安装 CLI 与实时 `quota.json` 冷却状态确定性裁决最优 `(Agent, Model)`，自动兼容 Codex `0.178+` 与旧版无头执行参数。
   - **阶段门禁状态机**：可视化编排多阶段流水线（后台自动持久化，支持显式 `.toml` 导入/导出），强制产物非空校验与测试命令失败自动回跳（`on_fail_goto`），一键跨端转译为原生 `.js`、`.workflow.yaml`、`.toml`、`.md` 斜杠命令或手动触发型 `SKILL.md`。

## 支持的 17 大配置同步客户端（及 22 款生命周期管理 Agent）

| 客户端 | Skills 启停 | MCP 启停 | 原生配置与技能路径（无损保注释/扩展字段） |
| :--- | :---: | :---: | :--- |
| **Claude Code** | 支持 | 支持 | `~/.claude.json` · `~/.claude/skills/` |
| **Codex CLI** | 支持 | 支持 | `~/.codex/config.toml`（`toml_edit` 保注释）· `~/.codex/skills/` |
| **Gemini CLI** | 支持 | 支持 | `~/.gemini/settings.json` · `~/.gemini/skills/` |
| **Oh My Pi (OMP)** | 支持 | 支持 | `~/.omp/agent/mcp.json`（保留 `$schema` 与 `disabledServers`）· `~/.omp/agent/skills/` |
| **Pi Coding Agent** | 支持 | 支持 | `~/.pi/agent/mcp.json`（`stdio` / Streamable HTTP）· `~/.pi/agent/skills/` |
| **Kimi Code CLI** | 支持 | 支持 | `~/.kimi-code/mcp.json`（支持 `KIMI_CODE_HOME`）· `~/.kimi-code/skills/` |
| **Antigravity** | 支持 | 支持 | `~/.gemini/antigravity/mcp_config.json` · `skills/` |
| **Cursor** | 支持 | 支持 | `~/.cursor/mcp.json` · `~/.cursor/skills/` |
| **Windsurf** | 支持 | 支持 | `~/.codeium/windsurf/mcp_config.json` · `~/.codeium/windsurf/skills/` |
| **OpenCode** | 支持 | 支持 | `~/.config/opencode/opencode.json[c]`（保注释）· `~/.config/opencode/skills/` |
| **VS Code / Copilot** | 支持 | 支持 | `Code/User/mcp.json`（保注释与 `inputs`）· `~/.copilot/skills/` |
| **Cline** | 支持 | 支持 | 多 IDE `cline_mcp_settings.json` / Cline CLI · `~/.cline/skills/` |
| **Roo Code** | 支持 | 支持 | 多 IDE `roo-cline/settings/mcp_settings.json` · `~/.roo/skills/` |
| **Kiro** | 支持 | 支持 | `~/.kiro/settings/mcp.json` · `~/.kiro/skills/` |
| **Trae** | 支持 | 支持 | `Trae/User/mcp.json` · `~/.trae/skills/` |
| **Zed** | 仅 MCP | 支持 | `~/.config/zed/settings.json`（`context_servers` 保注释） |
| **Claude Desktop** | 仅 MCP | 支持 | `Claude/claude_desktop_config.json` |

> **Agents 视图额外支持生命周期与缓存管理**：`OpenClaw`、`Qwen Code`、`Goose`、`Aider`、`Factory Droid`、`Amp`、`Crush` 等共 22 款本地 AI 工具。

## 快速开始

### 桌面端

运行 `preen` 启动基于 GPUI（`perch-ui`）的紫晶桌面工作台（支持常驻系统托盘、`Ctrl+K` / `⌘K` 命令面板、10 套主题与中/英双语实时切换）：

```bash
preen
```

### 命令行（CLI）

桌面端的全部能力均可通过 CLI 执行，所有子命令均支持 `--json` 结构化输出（随仓附带 [`skills/preen/SKILL.md`](skills/preen/SKILL.md) 供本地 AI 助手直接自省调用）：

```bash
# 1. 扫描本机 17 大客户端并预览/执行零破坏自动配置
preen scan --verbose
preen auto --dry-run
preen auto --agent detected --on-conflict skip

# 2. Skills 统一仓库（~/.agents/skills）、官方内置 preen Skill 安装、外链迁入与 GitHub 拉取
preen skill install-self --agent detected,universal
preen skill import https://github.com/anthropics/skills/tree/main/skills/webapp-testing --agent universal,claude
preen skill adopt my-external-skill
preen skill consolidate --all
preen skill sync
preen skill update --all

# 3. MCP 服务无损启停与握手 Token 诊断
preen mcp enable waldo --agent detected
preen doctor

# 4. 本机 22 款 AI Agent 盘点、卸载预览与安全缓存瘦身
preen agent list
preen agent clean codex --dry-run

# 5. 供应商与模型登记、429 独立冷却、确定性角色路由与阶段门禁工作流
preen provider add openai-pro --name "ChatGPT Pro" --window rolling --hours 5 --agents codex,omp
preen provider add-model gpt-5.2-codex --provider openai-pro --roles code,review --priority 95 --agents codex
preen route set-role code --description "主力代码实现与重构" --intents implement,refactor
preen route add-candidate code --agent codex --model gpt-5.2-codex --provider openai-pro
preen quota cooldown --model gpt-5.2-codex --for 45m --reason "429 rate limit"
preen route pick --role code --json

preen flow new feature-sop --name "标准研发流水线" --description "需求对齐 -> 实现 -> 测试验证"
preen flow enable feature-sop --agent detected
preen flow start feature-sop --slug auth-refactor --task "重构鉴权中间件" --json

# 6. 检查 Preen 自身 GitHub Releases 最新正式版本或执行 SHA-256 校验自更新
preen update --check
```

### 运行中升级工作流

新版 `flow start` 将已验证的定义按 SHA-256 存入 Preen 数据目录的 `flow-definitions/`，在运行状态中记录 `definition_hash`。同一实例的 `status`、`prompt`、`next` 和指定对应 `--workflow`、`--slug` 的 `context` 使用这个版本。路由与额度仍动态查询。新实例使用最新定义。迁移机器时请一并保留快照。

旧实例没有摘要，需从可信备份找回启动时的 TOML。核对原始阶段、产物和门禁后，在原工作区执行以下命令。已经固定的实例只接受摘要一致的恢复文件，快照损坏或丢失时不会自动切到新版。不要用同名 `start` 恢复，它会重置实例。

```bash
preen flow pin auth-refactor --from /trusted/backup/feature-sop.toml --json
preen flow status auth-refactor --json
```

Lite 的 `execution_guidance` 提醒宿主在规划时识别相同的编译范围，优先合并重构建，局部自测保留互补检查。仅在阶段契约允许时记录替代证据。由 `next` 执行完整终验，源码、配置或验证输入有变化时重新验证。Preen 不以历史退出码或日志替代门禁。宿主优先等待完成事件，无法订阅时采用限时退避查询。

### 从源码构建

完整桌面端基于 `gpui = "=0.3.0"` 与 `gpui_platform = "=0.3.0"`（推荐使用最新 Rust `stable` 工具链，如 `1.100+`；纯命令行模式支持 Rust `>= 1.92`）：

```bash
git clone https://github.com/izhimu/Preen.git
cd Preen

# 构建包含 GPUI 桌面端与 CLI 的完整二进制
cargo build --locked --release

# 仅构建纯命令行版本（零 GUI 依赖）
cargo build --locked --release --no-default-features
```

## Perch 系列工具

Preen 与以下项目共享 [`perch-ui`](https://github.com/izhimu/perch-ui) 组件底座，各自拥有独立的品牌主题色与清晰职责边界：

| 项目 | 品牌主题色 | 核心职责 |
| :--- | :--- | :--- |
| **Preen** | 紫水晶（Amethyst） | 本地多客户端 AI Skills、MCP、Agent 生命周期与确定性路由/工作流管理 |
| **[Waldo](https://github.com/izhimu/Waldo)** | 祖母绿（Emerald） | 分布式远程到本机的工作区隔离 MCP 安全网关 |
| **[Quaker](https://github.com/izhimu/Quaker)** | 蓝宝石（Sapphire） | 面向多语言全栈工程的本地服务启动与编排管理器 |

## 文档索引

- [系统架构与设计文档](docs/design.md) — 核心边界、六大子系统分层、跨进程锁账本与无损配置/转译机制
- [开发计划与里程碑](docs/roadmap.md) — 从 M0 底座搭建到 M7 多 Agent 额度路由与阶段工作流的演进记录
- [UI 视觉与主题规范](docs/ui-spec.md) — `perch-ui` 继承约束与 Preen 专属紫晶（Amethyst）主题色彩令牌

## 赞助支持

Preen 永久免费且开源。如果它帮你省去了在多个 AI 客户端之间来回同步配置与管理 Agent 的麻烦，欢迎请作者喝杯咖啡：

| 微信赞赏 | 支付宝 |
| :---: | :---: |
| <img src="assets/sponsor-wx.png" width="160" alt="微信赞赏码" /> | <img src="assets/sponsor-alipay.png" width="160" alt="支付宝收款码" /> |
| 微信扫码 | 支付宝扫码 |

海外及信用卡用户可前往爱发电支持：

[![爱发电](https://img.shields.io/badge/爱发电-支持作者-946ce6)](https://afdian.com/a/izhimu)
<!-- SPONSORS:START -->
还没有赞助者，来当第一个
<!-- SPONSORS:END -->

## 许可证

基于 [MIT License](LICENSE) 开源。
