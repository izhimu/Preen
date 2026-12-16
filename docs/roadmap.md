# Preen 开发计划与里程碑

围绕**专注本地 Skills 与 MCP 管理、按 Agent 即时启停**的核心定位，开发计划精简为四个紧凑里程碑（`M0`–`M3`），确保每一阶段交付物干净、内聚、可直接投入日常使用。

## 里程碑总览

| 阶段 | 目标版本 | 核心主题 | 关键交付物 |
| :--- | :---: | :--- | :--- |
| **M0** | `v0.1.0-alpha.1` | 工程骨架与专属紫晶主题 | 单包脚手架、Preen 紫晶深/浅色主题接入、无边框四栏导航窗口外壳 |
| **M1** | `v0.1.0-beta.1` | 核心管理引擎与 CLI 闭环 | `preen.toml` 注册表、三大主力 Agent 适配器、存量扫描与即时无损启停 |
| **M2** | `v0.1.0` | GPUI 桌面工作台 | 总览、Skills 管理、MCP 服务管理、设置页四大视图完整交互闭环 |
| **M3** | `v0.2.0` | 握手诊断、生态扩展与分发 | MCP 连通性与 Token 估算探测、更多 Agent 适配、Git 技能源与三端打包自更新 |

## M0：工程骨架与专属紫晶主题（Foundation & Brand Theme）

**目标**：建立符合 `perch-rs` 规范的单包工程底座与 Preen 专属紫晶视觉外观。

- [ ] 初始化单包 `Cargo.toml`（Rust Edition 2024，`#![forbid(unsafe_code)]`，`default = ["gui"]`，支持 `--no-default-features` 纯 CLI 构建）。
- [ ] 注册 Preen 专属品牌主题 **Preen Amethyst（紫晶深色 / 凝脂紫晶浅色）** 及通用 IDE 预设主题（不包含 Waldo / Quaker 专属品牌色），通过单调明度阶梯与 WCAG 对比度单测。
- [ ] 实现 `src/platform/` 跨平台路径、单实例锁与带写前备份的原子文件替换工具。
- [ ] 完成 `src/gui/shell.rs` 无边框窗口壳层（macOS 红绿灯 / Linux+Windows CSD 控制栏、合成器高斯模糊探测与实色回退、`Overview / Skills / MCP / Settings` 左侧导航与 `240ms` 主题过渡）。

**阶段验收标准**：`cargo test` 与 `cargo build --no-default-features` 零警告通过；桌面端窗口启动流畅、深浅色切换平滑。

## M1：核心管理引擎与 CLI 闭环（Core Engine & CLI）

**目标**：打通 Skills 与 MCP 的本地入库、存量导入及按 Agent 即时无损启停。

- [ ] 实现 `preen.toml` 注册表与 `state.json` 托管账本读写。
- [ ] 实现 `skill_store`：`SKILL.md` Frontmatter 校验、本地目录导入、跨平台软链挂载与原子复制回退。
- [ ] 落地首批三大 `AgentAdapter` 并打通即时开关应用（`core::apply`）：
  - **Claude Code**（`~/.claude.json` 保序原位编辑 + `~/.claude/skills/` 软链）
  - **Codex CLI**（`~/.codex/config.toml` 基于 `toml_edit` 保注释编辑 + `~/.codex/skills/` 软链）
  - **Gemini CLI**（`~/.gemini/settings.json` 原位编辑 + `~/.gemini/skills/` 软链）
- [ ] 实现 `preen scan --import` 存量扫描：识别本机已安装 Agent 中的现有 Skills 与 MCP 服务，支持去重收编。
- [ ] 完成 `preen skill`、`preen mcp`、`preen scan` CLI 子命令与 `--json` 输出。

**阶段验收标准**：通过 CLI 对任意 Skill 或 MCP 切换 Agent 启用状态后，目标 Agent 配置文件即时更新且原有手写注释与非托管配置 100% 完好无损。

## M2：GPUI 桌面工作台（Desktop Workbench）

**目标**：交付开箱即用的可视化 Skills 与 MCP 桌面管理体验。

- [ ] **总览页（Overview）**：紫晶辉光 Hero 汇总卡、本机已检测 Agent 状态卡片（展示各端当前已启用 Skills / MCP 数量及外部未纳管条目一键收编入口）。
- [ ] **Skills 页面**：左侧搜索与标签筛选列表，右侧展示 `SKILL.md` 内容预览、附属文件清单及**各 Agent 即时启用开关矩阵**；支持弹窗导入本地技能目录。
- [ ] **MCP 服务页面**：支持 `stdio` / `Streamable HTTP` / `SSE` 服务新增、编辑与删除，环境变量掩码显隐输入，以及**各 Agent 即时启用开关矩阵**。
- [ ] **设置页面（Settings）**：Preen 紫晶深/浅色与通用 IDE 主题切换、全局缩放比例、软链/复制策略选择及本机 Agent 配置文件路径查看（支持从备份快速恢复）。

**阶段验收标准**：无需手改任何 JSON / TOML 或手动建软链，在桌面端点击开关即可完成多 Agent 的 Skills 与 MCP 日常管理。

## M3：握手诊断、生态扩展与跨平台分发（Diagnostics & Release）

**目标**：补齐 MCP 健康自检、更多客户端适配与自动化构建发布体系。

- [ ] 实现 `mcp_probe`（桌面端“握手自检”按钮 + `preen doctor`）：测量握手耗时、列出工具清单并展示 **Schema Token 开销估算徽章**。
- [ ] 扩展 **Cursor**、**OpenCode**、**Windsurf / Cline** 等客户端适配器。
- [ ] 支持从 Git 仓库拉取和一键更新远程 Skills。
- [ ] 完善 `packaging/{linux,macos,windows}` 安装包资产、应用内自更新及 GitHub Actions `--locked` CI/Release 流水线。
- [ ] 随仓库提供 Preen 配套 `SKILL.md`，方便本地 AI 助手通过 `preen --json` 查询本机可用技能。
