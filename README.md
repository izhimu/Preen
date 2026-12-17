# <img src="assets/logo.svg" width="32" valign="middle" alt="Preen" /> Preen

[![Rust Edition 2024](https://img.shields.io/badge/Rust-Edition%202024-1d1e2b)](https://www.rust-lang.org/)
[![UI Foundation](https://img.shields.io/badge/GPUI-perch--ui-5b3cc4)](https://github.com/izhimu/perch-ui)
[![Platforms](https://img.shields.io/badge/Platform-Linux%20%7C%20macOS%20%7C%20Windows-4a5568)](#快速开始)
[![License: MIT](https://img.shields.io/badge/License-MIT-2f7d55)](LICENSE)

面向本地多 AI 客户端的 **Skills 与 MCP 服务管理工具**。

*Preen* 原意为鸟类梳理羽翼——将散落在各个本地 Agent 目录中的技能包与 MCP 配置集中收纳，按需为每个 Agent 一键启停。

## 为什么需要 Preen

同时使用 Claude Code、Codex、Gemini CLI、Cursor、Windsurf、OpenCode 或 Cline 时，本地扩展配置往往面临三个痛点：

- **目录割裂**：同一个 `SKILL.md` 需要在 `~/.claude`、`~/.codex`、`~/.gemini` 等多处重复拷贝，修改后极易版本失步。
- **配置异构**：不同 Agent 分别采用不同结构的 JSON 或 TOML 记录 MCP 服务，启动命令、环境变量与开关状态难以统一维护。
- **上下文冗余**：所有 MCP 服务常驻全开会占用大量系统提示词 Token，缺少在各 Agent 上快速按需开关的直观入口。

Preen 只做一件事：**集中管好本地 Skills 与 MCP 服务**。在一处维护资产，针对各 Agent 拨动开关即可即时完成软链挂载或原位配置更新，不驻留流量代理，也不破坏手写配置。

## 核心能力

- **Skills 统一仓库（本地 & GitHub）**：集中管理本地目录导入、新建模板或直接从 Git / GitHub 子目录 URL 拉取的 `SKILL.md` 技能包，支持一键拉取上游更新、外部编辑器打开目录，并在详情页按客户端一键挂载软链。
- **MCP 服务管理**：统一维护 `stdio`、`Streamable HTTP` 与 `SSE` 服务定义、`$` 环境变量引用（`${env:VAR}`）及敏感凭据遮罩，按客户端独立控制启停。
- **原位无损写入与快照回滚**：开关切换即时按各客户端原生 JSON / TOML 语法树原位增删托管条目，完整保留手写字段、注释与非托管配置，每次写入前自动保留滚动备份快照并支持一键恢复。
- **连通自检与开销评估**：按需探测 MCP 服务 JSON-RPC 握手耗时与工具清单，估算常驻系统提示词 Schema Token 占用，辅助精简高开销服务。
- **紫水晶 GPUI 桌面工作台**：内置专属紫晶深/浅色与 8 套中立 IDE 主题、**简体中文 / English** 双语实时切换、后台外部改动自动感知，以及带 SHA-256 校验的应用内自更新。

## 支持的 Agent 客户端

| 客户端 | Skills 启停 | MCP 启停 | 原生配置与技能路径 |
| :--- | :---: | :---: | :--- |
| **Claude Code** | 支持 | 支持 | `~/.claude.json` · `~/.claude/skills/` |
| **Codex CLI** | 支持 | 支持 | `~/.codex/config.toml`（保注释 AST）· `~/.codex/skills/` |
| **Gemini CLI** | 支持 | 支持 | `~/.gemini/settings.json` · `~/.gemini/skills/` |
| **Cursor** | 支持 | 支持 | `~/.cursor/mcp.json` · `~/.cursor/skills/` |
| **Windsurf** | 支持 | 支持 | `~/.codeium/windsurf/mcp_config.json` · `~/.codeium/windsurf/skills/` |
| **OpenCode** | 支持 | 支持 | `~/.config/opencode/opencode.json` · `~/.config/opencode/skills/` |
| **Cline (VS Code)** | 支持 | 支持 | VS Code `cline_mcp_settings.json` · `~/.cline/skills/` |

## 快速开始

### 桌面端

运行 `preen` 启动基于 GPUI 的可视化管理界面：

```bash
preen
```

### 命令行（CLI）

桌面端的全部管理操作均可通过 CLI 执行，所有子命令均支持 `--json` 结构化输出（随仓附带 [`skills/preen/SKILL.md`](skills/preen/SKILL.md) 供本地 AI 助手直接调用）：

```bash
# 扫描本机已安装的 7 大客户端并一键导入现有 Skills 与 MCP 服务
preen scan --import

# 从本地目录或 GitHub 子目录拉取 Skill，并在指定客户端立即挂载
preen skill import https://github.com/anthropics/skills/tree/main/skills/webapp-testing --agent claude,codex,gemini
preen skill update --all

# 针对指定客户端启用或停用某个 Skill（即时建立或移除软链）
preen skill enable rust-gpui-craft --agent claude,codex,cursor
preen skill disable webapp-e2e-runner --agent cursor

# 针对指定客户端启用或停用某个 MCP 服务（即时无损更新对应配置文件）
preen mcp enable waldo --agent claude,codex,gemini,windsurf,opencode
preen mcp disable playwright-heavy --agent cursor

# 按需检测已注册 MCP 服务的握手连通性与工具 Token 占用
preen doctor

# 检查 GitHub Releases 最新正式版本或执行应用内升级
preen update --check
```

### 从源码构建

需要支持 Rust Edition 2024（`>= 1.89`）的工具链及平台图形依赖：

```bash
git clone https://github.com/izhimu/Preen.git
cd Preen

# 构建包含 GPUI 桌面端与 CLI 的完整二进制
cargo build --locked --release

# 仅构建纯命令行版本（零 GUI 依赖）
cargo build --locked --release --no-default-features
```

## Perch 系列工具

Preen 与以下项目共享 [`perch-ui`](https://github.com/izhimu/perch-ui) 组件底座，各自拥有独立的品牌主题色与单一职责边界：

| 项目 | 品牌主题色 | 核心职责 |
| :--- | :--- | :--- |
| **Preen** | 紫水晶（Amethyst） | 本地 AI Skills 与 MCP 服务集中管理与按 Agent 启停 |
| **[Waldo](https://github.com/izhimu/Waldo)** | 祖母绿（Emerald） | 分布式远程到本机的工作区隔离 MCP 安全网关 |
| **[Quaker](https://github.com/izhimu/Quaker)** | 蓝宝石（Sapphire） | 面向多语言全栈工程的本地服务启动与编排管理器 |

## 文档索引

- [系统架构与设计文档](docs/design.md) — 核心边界、模块分层、存储结构与即时无损写入机制
- [开发计划与里程碑](docs/roadmap.md) — 从 M0 底座搭建到 M5 跨平台发布的完整交付记录
- [UI 视觉与主题规范](docs/ui-spec.md) — `perch-ui` 继承约束与 Preen 专属紫晶（Amethyst）主题色彩令牌

## 赞助支持

Preen 永久免费且开源。如果它帮你省去了在多个 AI 客户端之间来回同步 Skills 与 MCP 配置的麻烦，欢迎请作者喝杯咖啡：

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
