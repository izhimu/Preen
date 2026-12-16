# Preen 开发计划与里程碑

围绕**专注本地 Skills 与 MCP 管理、按客户端即时无损启停**的核心定位，开发路线覆盖 `M0`–`M5` 六个内聚阶段，现已全量落地并通过 `--locked` 校验。

## 里程碑总览

| 阶段 | 状态 | 核心主题 | 关键交付物 |
| :--- | :---: | :--- | :--- |
| **M0** | 已完成 | 工程骨架与专属紫晶主题 | Edition 2024 单包脚手架、`#![forbid(unsafe_code)]`、Preen 紫晶深/浅色 + 8 套 IDE 主题、无边框三主视图窗口外壳 |
| **M1** | 已完成 | 核心管理引擎与 CLI 闭环 | `preen.toml` + `state.json` 托管账本、软链/复制执行器、首批四大客户端无损适配器与 `--json` CLI |
| **M2** | 已完成 | GPUI 桌面工作台 | 总览、Skills 管理、MCP 服务管理三主视图 + `920×640px` 双栏分类设置工作台 |
| **M3** | 已完成 | 生态扩展、握手诊断与 Git 技能源 | 扩展至 7 大客户端（新增 Windsurf / OpenCode / Cline）、MCP 握手与 Token 估算探测、Git/GitHub 技能拉取更新、随仓 `skills/preen/SKILL.md` |
| **M4** | 已完成 | 桌面交互打磨与双语化 | 原生系统目录选择框、一键打开外部编辑器目录、技能元信息编辑、后台外部改动自动同步、中/英双语实时切换 |
| **M5** | 已完成 | 品牌资产、应用内自更新与三端发布 | 紫晶矢量图标与多端图标资源、SHA-256 校验自更新器 `src/update/`、`packaging/{linux,macos,windows}` 及 GitHub Actions `--locked` CI/Release 流水线 |

## M0：工程骨架与专属紫晶主题（Foundation & Brand Theme）

- [x] 初始化单包 `Cargo.toml`（Rust Edition 2024，`#![forbid(unsafe_code)]`，`default = ["gui"]`，支持 `--no-default-features` 纯 CLI 构建）。
- [x] 注册 Preen 专属品牌主题 **Preen Amethyst（紫晶深色 / 凝脂紫晶浅色）** 及 8 套中立 IDE 预设主题（零上层其他产品品牌色），通过单调明度阶梯与 WCAG 对比度单测。
- [x] 实现 `src/platform/` 跨平台路径、安全 `File::try_lock()` 单实例锁与带写前滚动备份的原子文件替换工具。
- [x] 完成 `src/gui/shell.rs` 无边框窗口壳层（macOS 红绿灯 / Linux+Windows CSD 控制栏、合成器高斯模糊实测与实色回退、左侧三主视图 + 底部独立设置齿轮按钮）。

## M1：核心管理引擎与 CLI 闭环（Core Engine & CLI）

- [x] 实现 `preen.toml` 注册表与 `state.json` 托管账本读写。
- [x] 实现 `skill_store`：`SKILL.md` Frontmatter 校验、本地目录导入、跨平台软链挂载与原子复制回退。
- [x] 落地 **Claude Code**、**Codex CLI**（`toml_edit` 保注释）、**Gemini CLI**、**Cursor** 适配器并打通即时开关应用（`core::apply`）。
- [x] 实现 `preen scan --import` 存量扫描与多客户端去重收编。
- [x] 完成 `preen skill`、`preen mcp`、`preen scan` CLI 子命令与 `--json` 输出。

## M2：GPUI 桌面工作台（Desktop Workbench）

- [x] **总览页（Overview）**：紫晶辉光 Hero 汇总卡、扁平细线 KPI 指标条、未纳管一键收编入口、2 列客户端状态卡片与单客户端批量启停弹窗。
- [x] **Skills 页面**：左侧搜索与状态筛选两行列表，右侧 2 列整卡可点客户端即时启用开关矩阵、`SKILL.md` 凹槽只读预览与附属文件清单。
- [x] **MCP 服务页面**：支持 `stdio` / `Streamable HTTP` / `SSE` 服务新增、编辑与删除，环境变量掩码显隐切换及客户端即时启用开关矩阵。
- [x] **设置工作台（Settings）**：统一 `920×640px` 双栏分类设置弹窗（主题矩阵、全局缩放、高斯模糊、减弱动画、软链/复制策略、客户端路径与一键恢复最近备份）。

## M3：握手诊断、7 大客户端生态与 Git 技能源（Ecosystem & Git Lifecycle）

- [x] 实现 `mcp_probe`（桌面端「握手自检」按钮 + `preen doctor`）：测量 JSON-RPC 握手耗时、列出工具清单并计算 **Schema Token 开销估算**。
- [x] 扩展 **Windsurf**（`mcp_config.json` `serverUrl`）、**OpenCode**（`opencode.json` `mcp` `local`/`remote`）与 **Cline (VS Code)**（`cline_mcp_settings.json`）适配器，支持 7 大主流客户端统一纳管。
- [x] 支持从 Git 仓库与 GitHub 子目录树 URL（`owner/repo/tree/branch/subpath`）拉取远程 Skills，并支持 `preen skill update [id|--all]` 与桌面端一键拉取更新。
- [x] 随仓库提供配套 `skills/preen/SKILL.md`，方便任意本地 AI 助手通过 `preen --json` 自省与管理本机技能与 MCP 服务。

## M4：桌面交互打磨、外部联动与双语化（Desktop Polish & i18n）

- [x] Skill 添加弹窗升级为三模式（本地目录 + 原生系统目录选择框 `prompt_for_paths` / Git 仓库拉取 / 新建模板），并支持二次编辑技能简介与标签。
- [x] Skills 详情页新增「打开目录」一键唤起系统文件管理器/外部编辑器。
- [x] 接入零解析开销的宿主配置文件 `mtime` 后台变更指纹检测，外部终端修改配置后桌面端自动刷新状态。
- [x] 在设置工作台 `外观与交互` 中落地 **简体中文 / English** 双语实时切换（持久化至 `ui.toml`）。

## M5：品牌图标、应用内自更新与三端打包流水线（Packaging & Release）

- [x] 制作 Preen 专属紫晶切面矢量图标 `assets/logo.svg`、`512×512` `assets/icon.png`、Windows 多尺寸 `assets/icon.ico` 及 `build.rs` 资源嵌入。
- [x] 实现零 `unsafe` 的 `src/update/` 应用内版本检查与 SHA-256 校验原子自更新（接入设置工作台第 4 分栏 `软件更新`、顶栏新版本胶囊提示与 `preen update` CLI）。
- [x] 完善 `packaging/{linux,macos,windows}`（`.tar.gz`、`--headless`、`.deb`、`.rpm`、`.AppImage`、macOS `.dmg`、Windows WiX `.msi` / `Setup.exe` / 便携 `.zip`）与 `.github/workflows/{ci,release}.yml` `--locked` 自动化构建发布流水线。
