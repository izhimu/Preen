# Preen UI 视觉与人体工学交互规范

## 1. 系列设计定位与上层主题实现边界

Preen 桌面端遵循 [`perch-ui/docs/ui-ux-specification.md`](../../perch-ui/docs/ui-ux-specification.md) 定义的系列基础 UI/UX 规范。底层 `perch-ui` 仅提供 `ThemeDescriptor` 主题抽象、跨平台 `shell` 窗口外壳与通用组件封装，不内置任何具体主题色板；**Preen 在自身上层 `src/gui/theme.rs` 中独立实现 `ThemeDescriptor`**，定义专属的紫水晶品牌主题及所需的中立 IDE 主题：

| 产品 | 上层独立实现品牌色 | 深色主强调色 | 浅色主强调色 | 品牌归属规则 |
| :--- | :--- | :---: | :---: | :--- |
| **Preen** | **紫水晶（Amethyst）** | `#B396FF` | `#5B3CC4` | 在 Preen 上层 `PreenTheme` 中实现并默认启用 |
| **Waldo** | **祖母绿（Emerald）** | `#78DDB9` | `#2F583B` | Waldo 上层私有实现，Preen 不引入 |
| **Quaker** | **蓝宝石（Sapphire）** | `#6EB2FF` | `#28559E` | Quaker 上层私有实现，Preen 不引入 |

## 2. 视觉降噪与人体工学 UX 准则（Ergonomic & High-Cohesion UX）

为避免工具类软件常见的“满屏徽章、路径与技术说明堆砌”，Preen 严格执行以下四条视觉层级与人体工学规范：

### 2.1 三级视觉权重（3-Tier Visual Hierarchy）

每个视图只允许存在**一个第一视觉焦点**：

- **L1 核心焦点（高对比度 + 品牌色响应）**：当前页面主标题、核心数字指标，以及详情面板中的 **Agent 启用开关卡片**。只有用户正在激活的主操作按钮和开启态开关才允许大面积填充 `accent` 紫晶色。
- **L2 结构导览（中性清晰文本 `text` / `muted`）**：资产名称、一句话职责描述、传输协议与健康圆点。列表项严格限制为**两行信息密度上限**（第一行名称 + 启用计数，第二行单行简介），禁止在列表行内堆叠多枚彩色标签。
- **L3 技术细节（渐进式披露 `subtle_text` / 折叠与二级抽屉）**：完整的配置文件路径、`SKILL.md` 源码正文、环境变量键值对与探测工具清单统一收拢于详情底部静默凹槽或“编辑”弹窗内；**严禁在常规界面文案中重复解释底层实现机制**（如“toml_edit 原位更新”等工程术语不出现在日常卡片表面）。

### 2.2 费茨定律与操作热区（Fitts's Law & Motor Ergonomics）

- **整卡可点热区**：针对各 Agent（Claude Code、Codex CLI、Gemini CLI、Cursor）的启停控件采用整块 `toggle_option_card` 作为点击热区（高度 `>= 52px`），点击卡片任意位置即可平滑切换开关，无需鼠标精确瞄准右侧 `36×20px` 小滑块。
- **高频动作定锚与统一 `28px` 微表面顶栏工具簇**：`44px` 顶栏右侧严格遵循 `perch-ui` 规范 **§4.2**，统一采用 `28px` 高度、`8px` 圆角、`surface` 底色 + `1px border_subtle` 描边、`gap: 6px` 的微表面工具簇（`[搜索… ⌘K / Ctrl+K]` → `[中/EN]` → `[☀/🌙]` → `1×16px` 竖向分割线 → `34×28px` `window_controls` 三键，顶栏右内边距 `pr: 10px`），彻底消除透明裸图标与带框按钮混搭；列表搜索框支持快捷键 `/` 一键聚焦；所有模态弹窗统一支持 `Esc` 与遮罩点击关闭。
- **独立双栏设置工作台弹窗（Settings Workbench Modal）**：低频的“设置”不占用左侧主导航栏位，改为左侧栏左下角独立的**齿轮图标按钮**（快捷键 `Ctrl+,` / `⌘,`），点击后以全系列统一的 **`920×640px` 双栏分类设置工作台浮层**（`perch_ui::components::settings_workbench_modal`）居中弹出，不打断用户当前正在浏览的 Skill 或 MCP 上下文。

## 3. Preen 专属品牌色板（Amethyst 紫晶）

Preen 默认提供 **Preen Amethyst Dark（`preen-dark` · 紫晶深色）** 与 **Preen Amethyst Light（`preen-light` · 凝脂紫晶浅色）**，严格满足 `perch_ui::theme::ThemePalette` 的单调明度阶梯与 WCAG AAA 对比度要求（正文相对所有表面对比度 `11.8:1 – 16.5:1`，`on_accent` 对比度 `6.90:1 – 7.71:1`）。

### 3.1 完整语义色彩令牌表

| 分组 | 令牌字段 (`ThemePalette`) | 紫晶深色 (`PreenDark`) | 紫晶浅色 (`PreenLight`) | 应用场景 |
| :--- | :--- | :---: | :---: | :--- |
| **表面层级** | `console_bg` | `#0E1017` | `#F2F2F7` | `SKILL.md` 预览凹槽、命令/端点代码框 |
| | `panel` | `#12151E` | `#ECEDF4` | 左侧通高品牌导航栏、分段胶囊滑槽底座 |
| | `background` | `#161A24` | `#F6F6FA` | 右侧主画布与 `44px` 轻量顶栏底色 |
| | `surface` | `#1C212E` | `#FDFDFF` | 主体内容卡片、Agent 卡片、次级按钮 |
| | `elevated` | `#232939` | `#FFFFFF` | 悬停抬升态、分段激活滑块、独立设置模态框主体 |
| | `input_bg` | `#11141D` | `#FFFFFF` | 搜索框与表单输入框常规底色 |
| | `input_focus_bg` | `#171C27` | `#FFFFFF` | 输入框聚焦态底色 |
| | `hero_bg` | `#1B1D2E` | `#EEEAFD` | 总览顶部 Hero 状态横幅微紫底色 |
| | `hero_border` | `#313352` | `#D7CFF6` | 总览顶部 Hero 状态横幅细描边 |
| **边框与交互** | `border_subtle` | `#222836` | `#E1E2EC` | 栏位分割线、卡片内部分割细线 |
| | `border` | `#2B3244` | `#CFD1DF` | 窗口外框、卡片与控件默认 `1px` 描边 |
| | `border_strong` | `#3A435A` | `#BAC0D2` | 悬停强化描边与独立模态弹窗外框 |
| | `selection` | `#262347` | `#E4DEFB` | 列表当前选中项高亮底色 |
| | `hover` | `#232939` | `#E7E8F2` | 列表行、导航项与图标按钮悬停底色 |
| | `ring` | `#B396FF` (`36%`) | `#5B3CC4` (`24%`) | 键盘焦点环与输入框激活外环 |
| **文字排版** | `text` | `#EEEEF6` | `#1D1E2B` | 标题、资产名称、核心统计数字 |
| | `muted` | `#9499AD` | `#5E6278` | 单行摘要、次要指标与常规图标 |
| | `subtle_text` | `#6E7489` | `#777C92` | 辅助元数据、占位符与快捷键提示 |
| | `on_accent` | `#160D2E` | `#FAF8FF` | 紫晶主按钮与激活开关圆点前景 |
| | `on_danger` | `#240909` | `#FFFFFF` | 危险确认按钮前景文字 |
| **品牌与状态** | `accent` | `#B396FF` | `#5B3CC4` | 主操作按钮、左侧导航激活竖条、开启态 Agent 开关、Hero 辉光弧 |
| | `accent_hover` | `#C4ADFF` | `#6B4BD6` | 主强调控件悬停态 |
| | `accent_active` | `#9C7AF2` | `#4A2EA8` | 主强调控件按下态 |
| | `secondary` | `#1F2433` | `#E8E9F3` | 低饱和中性胶囊与计数底色 |
| | `secondary_foreground` | `#D3D6E6` | `#4A2EA8` | 次要胶囊文字 |
| | `success` / `success_bright` | `#4CC998` / `#57D6A6` | `#2F7D55` | 在线/握手正常圆点 |
| | `warning` | `#E8A64B` | `#B07228` | 未纳管外部项提醒、中高 Token 占用提示 |
| | `danger` / `danger_hover` / `danger_active` | `#EF6B6B` / `#DC5252` / `#BF3F3F` | `#C94A4A` / `#B33B3B` / `#962D2D` | 握手异常、超高 Token 占用警示与移除动作 |

### 3.2 克制的领域点缀色

色彩点缀遵循“**90% 中性层 + 8% 紫晶主色 + 2% 状态/协议微点缀**”配比：仅在需要区分协议或高负载异常时使用细微色彩指示（如 MCP 协议微标采用海蓝宝 `#56D4DC` / `#0F7682`），常规标签一律使用中性 `secondary` 底色，保持画面干净高级。

## 4. 界面信息架构与 `perch-ui` 组件映射

### 4.1 六主视图 + 独立设置浮层

- **左侧通高导航栏（`204px`–`216px`）**：
  - 顶部：Preen 品牌徽标与双语副标题（`本地 AI 资产与编排` / `AI Assets & Routing`）。
  - 中部（`sidebar_nav_track`）：收敛 **总览（`Overview`）**、**Skills（`Skills`）**、**MCP 服务（`MCP`）**、**Agents（`Agents`）**、**供应商与模型（`Providers`）**、**工作流（`Workflows`）** 六大核心工作区入口（支持快捷键 `1..6` 快速切换）。
  - 底部工具条：安静展示已纳管 Skills 数量指示点（点击重新扫描） + 右侧独立的**设置齿轮图标按钮**（点击弹出设置模态框）。
- **总览（`Overview`）**：精炼的紫晶辉光 Hero 横幅（底部采用 `perch_ui::components::inline_kpi_strip` 内联四组大字号核心指标，遵循 `perch-ui` §3.3 大小字光学字面底对齐规则：`22px` 数字锁死 `line_height(22px)`、`12.2px` 标签锁死 `line_height(14px) + pb(2.5px)`，去除嵌套盒中盒与大小字基线错位）+ 2 列本机客户端概览卡（突出各客户端名称、当前启用数与快捷管理入口，点击任意已启用胶囊直达对应开关面板）。
- **Skills / MCP 服务（高内聚左列表右工作台）**：
  - 左栏（`272px`）：极简搜索框 + 分类胶囊 + 两行式高信噪比列表。
  - 右栏（主详情工作台）：顶部标题与编辑操作 → **核心焦点：2×2 整卡可点 Agent 即时启停矩阵** → 底部折叠/分段式技术信息区（`SKILL.md` 正文或 MCP 连通指标、掩码环境变量与工具清单）。
- **双栏设置工作台浮层（`Settings Workbench Modal`，`920×640px`）**：严格对齐 Perch 系列双栏分类设置规范（左 `206px` 分类导航轨 + 底部 Agent 状态与版本脚标，右独立滚动设置画布），按分类内聚“外观与交互（双列 `66×44px` 迷你工作台主题色卡矩阵 + `全部|深色|浅色` 筛选、界面缩放、合成器高斯模糊、减弱动画与快捷键速查）”“挂载与备份策略（软链/复制与滚动备份）”及“本机 Agent 路径诊断”。

### 4.2 壳层、圆角防尖角裁剪与动效继承

全面继承 `perch-ui` 的 `14px` 无边框窗口圆角（最大化/平铺自动直角）、macOS 红绿灯 / Linux+Windows CSD 原生控制栏、合成器高斯模糊自动探测回退、`240ms` `PaletteCrossfade` 主题交叉过渡、`180ms` 视图切换以及失焦/静止时的 0 FPS 按需渲染。

针对 GPUI `0.3.0` 中 `.overflow_hidden()` 仅裁剪轴对齐矩形框、不裁剪子层圆角背景（`perch-ui` 规范 **§5.3**）的底层约束，Preen 根视图严格执行双栏内圆角对齐：
- 外层 `framed` 绑定 `window_corner_radii(window, 14.0)`，仅在悬浮 CSD 模式下绘制 `1px` 窗口外描边，并将 `window_resize_handles(window)` 解耦挂载于最外层透明定位根容器。
- 左侧通高导航栏（`panel` 底色）显式绑定 `.rounded_tl(inner.top_left).rounded_bl(inner.bottom_left)`（`13px`）；右侧主工作区列显式绑定 `.rounded_tr(inner.top_right).rounded_br(inner.bottom_right)`（`13px`）并统一承载 `p.background`，内部 `unified_topbar` 与 `Skills` / `MCP` 子滚动面板保持透明底色，杜绝任何直角子背景刺出窗口四角弧线。
