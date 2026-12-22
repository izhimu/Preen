# Preen 开发计划与里程碑

围绕**专注本地 Skills、MCP、Agent 目录清理、供应商额度路由与确定性阶段工作流管理**的核心定位，开发路线覆盖 `M0`–`M7` 八个内聚阶段，现已全量落地、升级至 `gpui = "=0.3.0"` / `perch-ui` 最新主线并通过 `--locked` 校验。

## 里程碑总览

| 阶段 | 状态 | 核心主题 | 关键交付物 |
| :--- | :---: | :--- | :--- |
| **M0** | 已完成 | 工程骨架与专属紫晶主题 | Edition 2024 单包脚手架、`#![forbid(unsafe_code)]`、Preen 紫晶深/浅色 + 8 套 IDE 主题、无边框三主视图窗口外壳 |
| **M1** | 已完成 | 核心管理引擎与 CLI 闭环 | `preen.toml` + `state.json` 托管账本、软链/复制执行器、首批四大客户端无损适配器与 `--json` CLI |
| **M2** | 已完成 | GPUI 桌面工作台 | 总览、Skills 管理、MCP 服务管理三主视图 + `920×640px` 双栏分类设置工作台 |
| **M3** | 已完成 | 生态扩展、握手诊断与 Git 技能源 | 扩展至 7 大客户端（新增 Windsurf / OpenCode / Cline）、MCP 握手与 Token 估算探测、Git/GitHub 技能拉取更新、随仓 `skills/preen/SKILL.md` |
| **M4** | 已完成 | 桌面交互打磨与双语化 | 原生系统目录选择框、一键打开外部编辑器目录、技能元信息编辑、后台外部改动自动同步、中/英双语实时切换 |
| **M5** | 已完成 | 品牌资产、应用内自更新与三端发布 | 紫晶矢量图标与多端图标资源、SHA-256 校验自更新器 `src/update/`、`packaging/{linux,macos,windows}` 及 GitHub Actions `--locked` CI/Release 流水线 |
| **M6** | 已完成 | 16 客户端生态、标准技能库与 21 Agent 目录管理 | 扩展至 16 客户端无损 JSONC/TOML 适配器（含 OMP 与 Pi）、`~/.agents/skills` 标准目录与外链固化迁入、内置官方 `preen` Skill、常驻系统托盘/命令面板、21 款 Agent 扫描卸载与软链安全清理 |
| **M7** | 已完成 | 零预设额度池、确定性角色路由与阶段工作流 | 零硬编码预设 `Providers` 实时额度账本（`quota.json` 跨进程锁 + 读时自动解锁）、语义角色路由、Stage DAG 三重门禁状态机、后台无感持久化与 `.toml` 导入/导出 |

## M0：工程骨架与专属紫晶主题（Foundation & Brand Theme）

- [x] 初始化单包 `Cargo.toml`（Rust Edition 2024，`#![forbid(unsafe_code)]`，`default = ["gui"]`，支持 `--no-default-features` 纯 CLI 构建）。
- [x] 注册 Preen 专属品牌主题 **Preen Amethyst（紫晶深色 / 凝脂紫晶浅色）** 及 8 套中立 IDE 预设主题（零上层其他产品品牌色），通过单调明度阶梯与 WCAG 对比度单测。
- [x] 实现 `src/platform/` 跨平台路径、安全 `File::try_lock()` 单实例锁与带写前滚动备份的原子文件替换工具。
- [x] 完成 `src/gui/shell.rs` 无边框窗口壳层（macOS 红绿灯 / Linux+Windows CSD 控制栏、合成器高斯模糊实测与实色回退、左侧三主视图 + 底部独立设置齿轮按钮）。

## M1：核心管理引擎与 CLI 闭环（Core Engine & CLI）

- [x] 实现 `preen.toml` 注册表与 `state.json` 托管账本读写。
- [x] 实现 `skill_store`：`SKILL.md` Frontmatter 校验、本地目录导入、跨平台软链挂载与原子复制回退。
- [x] 落地 **Claude Code**、**Codex CLI**（`toml_edit` 保注释）、**Gemini CLI**、**Cursor** 适配器并打通即时开关应用（`core::apply`）。
- [x] 实现 `preen scan --import` 存量扫描与多客户端去重导入。
- [x] 完成 `preen skill`、`preen mcp`、`preen scan` CLI 子命令与 `--json` 输出。

## M2：GPUI 桌面工作台（Desktop Workbench）

- [x] **总览页（Overview）**：紫晶辉光 Hero 汇总卡、扁平细线 KPI 指标条、未纳管一键导入入口、2 列客户端状态卡片与单客户端批量启停弹窗。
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

- [x] 制作 Preen 专属紫晶等轴星芒矢量图标 `assets/logo.svg`、`512×512` `assets/icon.png`、Windows 多尺寸 `assets/icon.ico` 及 `build.rs` 资源嵌入。
- [x] 实现跨 Linux（`tar.gz`、`headless.tar.gz`、`AppImage`、`DEB`、`RPM`）、macOS（`DMG` `Preen.app` 与 `headless.tar.gz`）与 Windows（`portable.zip`、`headless.zip`、WiX `MSI`）的全平台 `src/update/` 应用内版本检查、SHA-256 校验与原子自更新重启握手（接入设置工作台第 4 分栏 `软件更新`、顶栏新版本胶囊提示与 `preen update` CLI）。
- [x] 完善 `packaging/{linux,macos,windows}`（`.tar.gz`、`--headless`、`.deb`、`.rpm`、`.AppImage`、macOS `.dmg`、Windows WiX `.msi` / `Setup.exe` / 便携 `.zip`）与 `.github/workflows/{ci,release}.yml` `--locked` 自动化构建发布流水线。

## M6：16 大客户端生态、`~/.agents/skills` 标准库与 21 Agent 生命周期管理

- [x] 升级默认技能仓库至跨工具开放标准 `~/.agents/skills`（自动平滑迁移旧版 `data_dir/skills`），支持自定义外部技能目录与项目工作区扫描源（`[[skill_sources]]`）及零拷贝原位纳管（`preen skill adopt`）。
- [x] 新增 **Oh My Pi (OMP)**、**Pi Coding Agent**、**Antigravity**、**VS Code / Copilot**、**Roo Code**、**Kiro**、**Trae**、**Zed**、**Claude Desktop** 适配器（达 16 款主流宿主），实现保留全文件 `//` / `/* */` 注释的 JSONC 顶层切片写回与多 IDE 宿主独立滚动备份。
- [x] 新增 **Agents** 主视图与 `preen agent` CLI：支持 21 款主流 CLI 与桌面 IDE Agent 的跨渠道二进制识别、一键卸载，以及 `SafeSlim` / `FullReset`（带配置快照与软链防穿透保护）两级空间清理。
- [x] 落地跨平台常驻系统托盘（Linux `ksni` 纯 D-Bus / Windows & macOS `tray-icon`）、`440px` 关闭确认弹窗与 `Ctrl+K` / `⌘K` 全局快捷命令面板。

## M7：零守护进程供应商额度池、确定性角色路由与 Stage DAG 工作流

- [x] 新增 **Providers** 主视图与 `preen provider` / `preen quota` CLI：基于 `.preen-quota.lock` 排他锁与读时跨周期自动解锁管理多订阅池与单模型独立 429 冷却，支持 8 秒超时保护的本地额度探针命令。
- [x] 新增 **Workflows** 双模工作台与 `preen route` / `preen flow` CLI：落地 `fast` / `design` / `code` / `review` 确定性角色路由器与 `~/.agents/skills/preen-routing-policy/SKILL.md` 自动生成。
- [x] 实现 `~/.agents/workflows/*.toml` 阶段门禁状态机（产物相对路径校验、带环境变量隔离与超时的测试门禁自动打回回环、人工审批锁）、Codex `0.178+` 与旧版 CLI 参数自适应无头调度，以及跨客户端原生命令/工作流触发器无损编译挂载。
