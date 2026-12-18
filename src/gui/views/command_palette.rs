//! Quick Command Palette (`Ctrl+K` / `⌘K`): fuzzy jump across Views, global ergonomic actions
//! (Auto-Configure, Sync All, Rescan, Add Skill, Add MCP, Probe All, Skill Sources, Settings,
//! Theme & Language), and any managed/external Skill or MCP Server by name.

use gpui::{
    AnyElement, Context, Corners, FontWeight, Pixels, SharedString, Window, div, prelude::*,
};
use perch_ui::{
    Color, IconName, ThemeDescriptor, ThemePalette,
    components::{apply_stateful_corners, key_hint},
    icons::svg_icon,
    ui_length,
};

use crate::{
    core::{
        agent_manager::{AgentPresence, ManagedAgentId, format_bytes},
        skill_store::BUILTIN_PREEN_SKILL_ID,
    },
    gui::{
        state::{ActiveModal, PrimaryView, SettingsCategory, UiLocale},
        views::{PreenAppView, mod_shortcut_prefix},
    },
};

#[derive(Clone, Debug)]
pub(super) enum PaletteAction {
    SwitchView(PrimaryView),
    OpenAutoConfigure,
    RunQuickSync,
    RescanHost,
    OpenAddSkill,
    InstallBuiltinPreenSkill,
    OpenAddMcp,
    OpenPasteMcpJson,
    OpenAddProvider,
    OpenAddWorkflow,
    OpenAddRoutingRole,
    OpenSkillSources,
    ProbeAllMcps,
    OpenSettings(SettingsCategory),
    ToggleTheme,
    ToggleLocale,
    JumpSkill(String),
    JumpExternalSkill(String),
    JumpMcp(String),
    JumpManagedAgent(ManagedAgentId),
    JumpProvider(String),
    JumpWorkflow(String),
}

#[derive(Clone, Debug)]
pub(super) struct PaletteEntry {
    pub id: String,
    pub label: String,
    pub category: &'static str,
    pub detail: String,
    pub shortcut: Option<String>,
    pub icon: IconName,
    pub action: PaletteAction,
}

impl PreenAppView {
    pub(super) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette_input
            .update(cx, |inp, cx| inp.clear(cx));
        self.runtime.command_palette.reset();
        self.runtime.modal_error = None;
        self.active_modal = Some(ActiveModal::CommandPalette);
        self.command_palette_input
            .update(cx, |inp, cx| inp.focus(window, cx));
        cx.notify();
    }

    pub(super) fn collect_command_palette_entries(&self, cx: &Context<Self>) -> Vec<PaletteEntry> {
        let loc = self.ui_prefs.locale;
        let mod_p = mod_shortcut_prefix();
        let query = self
            .command_palette_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();

        let pending = self.runtime.scan_report.pending_attention_count();
        let cat_nav = loc.tr("导航", "Navigate");
        let cat_action = loc.tr("快捷操作", "Action");
        let cat_skill = "Skill";
        let cat_ext_skill = loc.tr("外部 Skill", "External Skill");
        let cat_mcp = "MCP";

        let mut all =
            vec![
            PaletteEntry {
                id: "cmd-auto-config".into(),
                label: loc
                    .tr("一键自动配置与同步预览…", "Auto-Configure & Sync Preview…")
                    .into(),
                category: cat_action,
                detail: if pending > 0 {
                    match loc {
                        UiLocale::ZhCn => format!("检测到 {pending} 项未纳管或偏移配置"),
                        UiLocale::EnUs => format!("{pending} unmanaged or drifted items detected"),
                    }
                } else {
                    loc.tr(
                        "检查并预览可自动同步的配置项",
                        "Preview safe auto-configuration plan",
                    )
                    .into()
                },
                shortcut: Some(format!("{mod_p}Shift+S")),
                icon: IconName::Flow,
                action: PaletteAction::OpenAutoConfigure,
            },
            PaletteEntry {
                id: "cmd-quick-sync".into(),
                label: loc.tr("立即执行一键同步", "Quick Sync Now").into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "无损导入外部资产并修复偏移挂载",
                        "Import unmanaged assets and repair drift",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Refresh,
                action: PaletteAction::RunQuickSync,
            },
            PaletteEntry {
                id: "cmd-rescan".into(),
                label: loc
                    .tr(
                        "重新扫描客户端与技能目录",
                        "Rescan Clients & Skill Directories",
                    )
                    .into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "检测全部 16 个主流 AI 客户端状态",
                        "Scan all 16 mainstream AI clients",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p}R")),
                icon: IconName::Activity,
                action: PaletteAction::RescanHost,
            },
            PaletteEntry {
                id: "cmd-add-skill".into(),
                label: loc.tr("导入或新建 Skill…", "Import or New Skill…").into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "从本地目录、GitHub 仓库或空白模板添加",
                        "Add from local folder, GitHub URL, or template",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Plus,
                action: PaletteAction::OpenAddSkill,
            },
            PaletteEntry {
                id: "cmd-install-preen-skill".into(),
                label: if self.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID) {
                    loc.tr("同步更新内置 Preen 官方 Skill", "Update Official Preen Skill")
                        .into()
                } else {
                    loc.tr("安装内置 Preen 官方 Skill", "Install Official Preen Skill")
                        .into()
                },
                category: cat_action,
                detail: loc
                    .tr(
                        "写入 ~/.agents/skills/preen/SKILL.md 供 AI 客户端调用 preen CLI",
                        "Write ~/.agents/skills/preen/SKILL.md for AI agents to drive preen CLI",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Download,
                action: PaletteAction::InstallBuiltinPreenSkill,
            },
            PaletteEntry {
                id: "cmd-add-mcp".into(),
                label: loc.tr("新增 MCP 服务…", "Add MCP Server…").into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "通过表单配置 Stdio / HTTP / SSE MCP",
                        "Configure Stdio, HTTP, or SSE MCP server",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Cpu,
                action: PaletteAction::OpenAddMcp,
            },
            PaletteEntry {
                id: "cmd-paste-mcp-json".into(),
                label: loc
                    .tr("粘贴 JSON 导入 MCP 服务…", "Paste MCP JSON Snippet…")
                    .into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "直接粘贴 mcpServers JSON 片段批量导入",
                        "Paste standard mcpServers JSON for 1-click import",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Code,
                action: PaletteAction::OpenPasteMcpJson,
            },
            PaletteEntry {
                id: "cmd-skill-sources".into(),
                label: loc
                    .tr("管理技能扫描目录…", "Manage Skill Directories…")
                    .into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "查看 ~/.agents/skills 与自定义技能文件夹",
                        "View ~/.agents/skills and custom skill folders",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Folders,
                action: PaletteAction::OpenSkillSources,
            },
            PaletteEntry {
                id: "cmd-add-provider".into(),
                label: loc.tr("新增 AI 供应商…", "Add AI Provider…").into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "创建订阅或按量 API 额度池并绑定客户端",
                        "Create a subscription or API pool and bind CLI agents",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Activity,
                action: PaletteAction::OpenAddProvider,
            },
            PaletteEntry {
                id: "cmd-add-workflow".into(),
                label: loc.tr("新建阶段工作流…", "New Stage Workflow…").into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "创建确定性多阶段流水线并分发至客户端",
                        "Create a deterministic multi-stage workflow pipeline",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Flow,
                action: PaletteAction::OpenAddWorkflow,
            },
            PaletteEntry {
                id: "cmd-add-routing-role".into(),
                label: loc.tr("新增语义路由角色…", "Add Routing Role…").into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "配置角色职责与多 Agent 候选降级梯队",
                        "Configure a semantic role and fallback candidate ladder",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Sliders,
                action: PaletteAction::OpenAddRoutingRole,
            },
            PaletteEntry {
                id: "cmd-probe-all".into(),
                label: loc.tr("全部 MCP 握手自检", "Probe All MCP Servers").into(),
                category: cat_action,
                detail: loc
                    .tr(
                        "检测工具连通性与常驻上下文 Token 开销",
                        "Measure handshake health and context token overhead",
                    )
                    .into(),
                shortcut: None,
                icon: IconName::Pulse,
                action: PaletteAction::ProbeAllMcps,
            },
            PaletteEntry {
                id: "nav-overview".into(),
                label: PrimaryView::Overview.title_localized(loc).into(),
                category: cat_nav,
                detail: loc
                    .tr(
                        "客户端概览与一键自动配置",
                        "Client status hub and auto-configure",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p}1")),
                icon: IconName::Home,
                action: PaletteAction::SwitchView(PrimaryView::Overview),
            },
            PaletteEntry {
                id: "nav-skills".into(),
                label: PrimaryView::Skills.title_localized(loc).into(),
                category: cat_nav,
                detail: loc
                    .tr(
                        "统一管理本地、Git 与外部目录技能",
                        "Manage local, Git, and external skills",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p}2")),
                icon: IconName::FileText,
                action: PaletteAction::SwitchView(PrimaryView::Skills),
            },
            PaletteEntry {
                id: "nav-mcp".into(),
                label: PrimaryView::Mcp.title_localized(loc).into(),
                category: cat_nav,
                detail: loc
                    .tr(
                        "管理 MCP 服务与按客户端启用矩阵",
                        "Manage MCP servers and client matrix",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p}3")),
                icon: IconName::Cpu,
                action: PaletteAction::SwitchView(PrimaryView::Mcp),
            },
            PaletteEntry {
                id: "nav-agents".into(),
                label: PrimaryView::Agents.title_localized(loc).into(),
                category: cat_nav,
                detail: loc
                    .tr(
                        "扫描管理 CLI 与桌面 Agent 命令、卸载与目录清理",
                        "Scan & manage CLI and desktop agent binaries, uninstallation, and user data",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p}4")),
                icon: IconName::Terminal,
                action: PaletteAction::SwitchView(PrimaryView::Agents),
            },
            PaletteEntry {
                id: "nav-providers".into(),
                label: PrimaryView::Providers.title_localized(loc).into(),
                category: cat_nav,
                detail: loc
                    .tr(
                        "管理 AI 供应商订阅池、模型字典、实时余量与 429 冷却状态",
                        "Manage AI subscriptions, model roster, live quota, and 429 cooldowns",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p}5")),
                icon: IconName::Activity,
                action: PaletteAction::SwitchView(PrimaryView::Providers),
            },
            PaletteEntry {
                id: "nav-workflows".into(),
                label: PrimaryView::Workflows.title_localized(loc).into(),
                category: cat_nav,
                detail: loc
                    .tr(
                        "管理确定性阶段 DAG 流水线、多 Agent 角色路由与跨端编译分发",
                        "Manage deterministic stage DAG pipelines, role routing, and transpilation",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p}6")),
                icon: IconName::Flow,
                action: PaletteAction::SwitchView(PrimaryView::Workflows),
            },
            PaletteEntry {
                id: "cmd-settings".into(),
                label: loc.tr("打开软件设置", "Open Settings").into(),
                category: cat_nav,
                detail: loc
                    .tr(
                        "主题、语言、托盘行为、技能目录与备份恢复",
                        "Theme, language, tray, skill sources, and recovery",
                    )
                    .into(),
                shortcut: Some(format!("{mod_p},")),
                icon: IconName::Settings,
                action: PaletteAction::OpenSettings(SettingsCategory::Appearance),
            },
            PaletteEntry {
                id: "cmd-toggle-theme".into(),
                label: loc
                    .tr("切换深色 / 浅色主题", "Toggle Dark / Light Theme")
                    .into(),
                category: cat_action,
                detail: self.ui_prefs.theme.name_localized(loc).into(),
                shortcut: Some(format!("{mod_p}D")),
                icon: if self.ui_prefs.theme.is_dark() {
                    IconName::Sun
                } else {
                    IconName::Moon
                },
                action: PaletteAction::ToggleTheme,
            },
            PaletteEntry {
                id: "cmd-toggle-locale".into(),
                label: loc
                    .tr(
                        "切换界面语言（中文 / English）",
                        "Switch Language (中文 / English)",
                    )
                    .into(),
                category: cat_action,
                detail: self.ui_prefs.locale.label().into(),
                shortcut: Some(format!("{mod_p}L")),
                icon: IconName::Globe,
                action: PaletteAction::ToggleLocale,
            },
        ];

        // Managed Skills
        for item in &self.runtime.skill_catalog_snapshot.skills {
            if item.is_managed {
                all.push(PaletteEntry {
                    id: format!("skill-{}", item.id),
                    label: item.id.clone(),
                    category: cat_skill,
                    detail: item.summary.clone(),
                    shortcut: None,
                    icon: IconName::FileText,
                    action: PaletteAction::JumpSkill(item.id.clone()),
                });
            } else {
                all.push(PaletteEntry {
                    id: format!("ext-skill-{}", item.id),
                    label: item.id.clone(),
                    category: cat_ext_skill,
                    detail: item.summary.clone(),
                    shortcut: None,
                    icon: IconName::FolderOpen,
                    action: PaletteAction::JumpExternalSkill(item.id.clone()),
                });
            }
        }

        // Managed MCP Servers
        for (id, entry) in &self.config.mcp_servers {
            all.push(PaletteEntry {
                id: format!("mcp-{id}"),
                label: id.clone(),
                category: cat_mcp,
                detail: format!(
                    "{} · {}",
                    entry.transport.display_label(),
                    entry.endpoint_summary_localized(loc)
                ),
                shortcut: None,
                icon: IconName::Cpu,
                action: PaletteAction::JumpMcp(id.clone()),
            });
        }

        // Installed or Residual Managed Agents
        for item in &self.runtime.agent_inventory.items {
            if item.presence == AgentPresence::NotInstalled && query.is_empty() {
                continue;
            }
            all.push(PaletteEntry {
                id: format!("agent-{}", item.id.as_str()),
                label: item.id.display_name().to_string(),
                category: "Agent",
                detail: format!(
                    "{} · {}",
                    item.presence.label_localized(loc),
                    format_bytes(item.total_data_bytes)
                ),
                shortcut: None,
                icon: IconName::Terminal,
                action: PaletteAction::JumpManagedAgent(item.id),
            });
        }

        // Managed Providers
        for (pid, pcfg) in &self.config.providers {
            all.push(PaletteEntry {
                id: format!("provider-{pid}"),
                label: pcfg.name.clone(),
                category: PrimaryView::Providers.title_localized(loc),
                detail: format!("{pid} · {}", pcfg.window_kind.label_localized(loc)),
                shortcut: None,
                icon: IconName::Activity,
                action: PaletteAction::JumpProvider(pid.clone()),
            });
        }

        // Managed Stage Workflows
        for wf in &self.runtime.workflows_catalog {
            all.push(PaletteEntry {
                id: format!("workflow-{}", wf.id),
                label: wf.name.clone(),
                category: PrimaryView::Workflows.title_localized(loc),
                detail: wf.description.clone(),
                shortcut: None,
                icon: IconName::Flow,
                action: PaletteAction::JumpWorkflow(wf.id.clone()),
            });
        }

        if query.is_empty() {
            return all.into_iter().take(18).collect();
        }

        all.into_iter()
            .filter(|e| {
                e.label.to_ascii_lowercase().contains(&query)
                    || e.detail.to_ascii_lowercase().contains(&query)
                    || e.category.to_ascii_lowercase().contains(&query)
            })
            .take(18)
            .collect()
    }

    pub(super) fn execute_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(window, cx);
        match action {
            PaletteAction::SwitchView(v) => {
                self.active_view = v;
                cx.notify();
            }
            PaletteAction::OpenAutoConfigure => {
                self.open_sync_preview_modal(false, cx);
            }
            PaletteAction::RunQuickSync => {
                self.trigger_quick_auto_sync(cx);
            }
            PaletteAction::RescanHost => {
                self.refresh_host_scan_async(true, cx);
            }
            PaletteAction::OpenAddSkill => {
                self.open_skill_create_modal(cx);
            }
            PaletteAction::InstallBuiltinPreenSkill => {
                let is_new = !self.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID);
                self.active_view = PrimaryView::Skills;
                self.install_or_update_builtin_preen_skill_ui(is_new, cx);
            }
            PaletteAction::OpenAddMcp => {
                self.open_mcp_editor(None, false, cx);
            }
            PaletteAction::OpenPasteMcpJson => {
                self.open_mcp_editor(None, true, cx);
            }
            PaletteAction::OpenAddProvider => {
                self.active_view = PrimaryView::Providers;
                self.open_provider_editor(None, cx);
            }
            PaletteAction::OpenAddWorkflow => {
                self.active_view = PrimaryView::Workflows;
                self.runtime.workflow_sub_mode = crate::gui::state::WorkflowSubMode::Pipelines;
                self.open_workflow_editor(None, cx);
            }
            PaletteAction::OpenAddRoutingRole => {
                self.active_view = PrimaryView::Workflows;
                self.runtime.workflow_sub_mode = crate::gui::state::WorkflowSubMode::RoleRouting;
                self.open_routing_role_editor(None, cx);
            }
            PaletteAction::OpenSkillSources => {
                self.open_skill_sources_modal(cx);
            }
            PaletteAction::ProbeAllMcps => {
                self.active_view = PrimaryView::Mcp;
                self.trigger_probe_all_mcps(cx);
            }
            PaletteAction::OpenSettings(cat) => {
                self.runtime.settings_category = cat;
                self.active_modal = Some(ActiveModal::Settings);
                cx.notify();
            }
            PaletteAction::ToggleTheme => {
                let next = self.ui_prefs.theme.toggled_mode_pair();
                self.apply_theme(next, cx);
            }
            PaletteAction::ToggleLocale => {
                let next = match self.ui_prefs.locale {
                    UiLocale::ZhCn => UiLocale::EnUs,
                    UiLocale::EnUs => UiLocale::ZhCn,
                };
                self.apply_locale(next, cx);
            }
            PaletteAction::JumpSkill(id) => {
                self.active_view = PrimaryView::Skills;
                self.runtime.selected_skill = Some(id);
                self.runtime.selected_external_skill = None;
                cx.notify();
            }
            PaletteAction::JumpExternalSkill(id) => {
                self.active_view = PrimaryView::Skills;
                self.runtime.selected_external_skill = Some(id);
                self.runtime.selected_skill = None;
                cx.notify();
            }
            PaletteAction::JumpMcp(id) => {
                self.active_view = PrimaryView::Mcp;
                self.runtime.selected_mcp = Some(id);
                cx.notify();
            }
            PaletteAction::JumpManagedAgent(agent_id) => {
                if self
                    .runtime
                    .agent_inventory
                    .get(agent_id)
                    .is_some_and(|i| i.presence == AgentPresence::NotInstalled)
                {
                    self.runtime.agent_show_uninstalled = true;
                }
                self.active_view = PrimaryView::Agents;
                self.runtime.selected_managed_agent = Some(agent_id);
                cx.notify();
            }
            PaletteAction::JumpProvider(pid) => {
                self.active_view = PrimaryView::Providers;
                self.runtime.selected_provider = Some(pid);
                cx.notify();
            }
            PaletteAction::JumpWorkflow(wf_id) => {
                self.active_view = PrimaryView::Workflows;
                self.runtime.workflow_sub_mode = crate::gui::state::WorkflowSubMode::Pipelines;
                self.runtime.selected_workflow = Some(wf_id);
                cx.notify();
            }
        }
    }

    pub(super) fn execute_selected_palette_entry(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.collect_command_palette_entries(cx);
        if entries.is_empty() {
            return;
        }
        let idx = self
            .runtime
            .command_palette
            .selected_index
            .min(entries.len() - 1);
        let action = entries[idx].action.clone();
        self.execute_palette_action(action, window, cx);
    }

    pub(super) fn render_command_palette_modal(
        &self,
        p: &ThemePalette,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let prog = progress.clamp(0.0, 1.0);
        let scrim_c = p.scrim.alpha(p.scrim.a * prog);
        let entries = self.collect_command_palette_entries(cx);
        let sel_idx = if entries.is_empty() {
            0
        } else {
            self.runtime
                .command_palette
                .selected_index
                .min(entries.len() - 1)
        };

        let rows: Vec<AnyElement> = entries
            .into_iter()
            .enumerate()
            .map(|(idx, entry)| {
                let is_sel = idx == sel_idx;
                let row_bg = if is_sel {
                    p.selection
                } else {
                    Color::TRANSPARENT
                };
                let hover_bg = if is_sel { p.selection } else { p.hover };
                let icon_c = if is_sel { p.accent } else { p.muted };
                let border_c = if is_sel {
                    p.accent.alpha(0.45)
                } else {
                    Color::TRANSPARENT
                };
                let action = entry.action.clone();

                div()
                    .id(SharedString::from(format!("cmd-pal-row-{}", entry.id)))
                    .w_full()
                    .px(ui_length(12.0))
                    .py(ui_length(8.5))
                    .rounded(ui_length(9.0))
                    .border_1()
                    .border_color(border_c.to_hsla())
                    .bg(row_bg)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.execute_palette_action(action.clone(), window, cx);
                    }))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(ui_length(10.0))
                            .child(svg_icon(entry.icon, 15.0, icon_c))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(1.5))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(7.0))
                                            .child(
                                                div()
                                                    .text_size(ui_length(13.0))
                                                    .font_weight(if is_sel {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(p.text.to_hsla())
                                                    .truncate()
                                                    .child(entry.label),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .px(ui_length(6.0))
                                                    .py(ui_length(1.0))
                                                    .rounded(ui_length(4.5))
                                                    .bg(p.secondary)
                                                    .text_size(ui_length(10.2))
                                                    .text_color(p.subtle_text.to_hsla())
                                                    .child(entry.category),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.3))
                                            .text_color(p.muted.to_hsla())
                                            .truncate()
                                            .child(entry.detail),
                                    ),
                            ),
                    )
                    .when_some(entry.shortcut, |row, sc| {
                        row.child(
                            div()
                                .flex_none()
                                .px(ui_length(7.0))
                                .py(ui_length(2.5))
                                .rounded(ui_length(5.5))
                                .bg(p.panel)
                                .border_1()
                                .border_color(p.border_subtle.to_hsla())
                                .font_family("monospace")
                                .text_size(ui_length(10.8))
                                .text_color(p.muted.to_hsla())
                                .child(sc),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        apply_stateful_corners(div().id("preen-command-palette-scrim"), scrim_corners)
            .absolute()
            .inset_0()
            .pt(ui_length(72.0))
            .px(ui_length(20.0))
            .pb(ui_length(20.0))
            .bg(scrim_c)
            .when(interactive, |d| {
                d.occlude().on_click(cx.listener(|this, _, window, cx| {
                    this.close_modal(window, cx);
                }))
            })
            .flex()
            .items_start()
            .justify_center()
            .child(
                div()
                    .id("preen-command-palette-card")
                    .relative()
                    .top(ui_length((1.0 - prog) * 8.0))
                    .opacity(prog)
                    .w(ui_length(580.0))
                    .max_w_full()
                    .rounded(ui_length(p.radius_lg))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_strong.to_hsla())
                    .shadow_xl()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .when(interactive, |d| {
                        d.on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_, _, cx| {
                            cx.stop_propagation();
                        })
                    })
                    .child(
                        div()
                            .w_full()
                            .p(ui_length(12.0))
                            .border_b_1()
                            .border_color(p.border_subtle.to_hsla())
                            .child(self.command_palette_input.clone()),
                    )
                    .child(
                        div()
                            .id("preen-command-palette-list")
                            .w_full()
                            .max_h(ui_length(348.0))
                            .overflow_y_scroll()
                            .px(ui_length(8.0))
                            .pt(ui_length(8.0))
                            .pb(ui_length(10.0))
                            .flex()
                            .flex_col()
                            .gap(ui_length(3.0))
                            .child(if rows.is_empty() {
                                div()
                                    .py(ui_length(28.0))
                                    .flex()
                                    .justify_center()
                                    .text_size(ui_length(12.2))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child(loc.tr(
                                        "未找到匹配的命令或资产",
                                        "No matching commands or assets",
                                    ))
                                    .into_any_element()
                            } else {
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(3.0))
                                    .children(rows)
                                    .into_any_element()
                            }),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(ui_length(14.0))
                            .py(ui_length(8.0))
                            .bg(p.panel)
                            .border_t_1()
                            .border_color(p.border_subtle.to_hsla())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(12.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(14.0))
                                    .child(key_hint(p, "↑↓", loc.tr("选择", "Navigate")))
                                    .child(key_hint(p, "Enter", loc.tr("执行", "Run")))
                                    .child(key_hint(p, "Esc", loc.tr("关闭", "Dismiss"))),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(11.0))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child(loc.tr("Preen 快捷命令", "Preen Quick Command")),
                            ),
                    ),
            )
            .into_any_element()
    }
}
