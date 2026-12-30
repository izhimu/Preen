//! Task-scoped overlays for Preen: modal dispatcher, single-Agent batch toggle drawer (with
//! search & Enable/Disable All), 3-mode Skill local/Git/create modal, Skill metadata edit modal,
//! Dual-Mode MCP Editor (`Form` with structured KV rows & inline live handshake probe, plus
//! `Paste JSON` multi-server snippet import), and danger confirmation alert dialogs.

use std::path::Path;

use gpui::{
    AnyElement, Context, Corners, FontWeight, MouseButton, PathPromptOptions, Pixels, SharedString,
    div, prelude::*, px,
};
use perch_ui::{
    Color, IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, alert_dialog_overlay, apply_stateful_corners, button,
        button_with_spinner, ergonomic_switch_tile, modal_overlay, segmented_pill_group,
        segmented_pill_item_sized, status_dot, toggle_chip,
    },
    icons::svg_icon,
    ui_length,
};

use crate::{
    adapters::parse_mcp_json_snippet,
    core::{
        agent_manager::ManagedAgentId,
        model::{AgentId, McpTransport},
        provider_quota::QuotaWindowKind,
        workflow::WorkflowStageKind,
    },
    gui::{
        state::{
            ActiveModal, AgentBatchTab, McpEditorMode, SkillListFilter, SkillModalMode, UiLocale,
        },
        views::{PreenAppView, centered_segmented_pill_item},
    },
    secret::mask_display_value,
};

impl PreenAppView {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_active_modal(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        modal: &ActiveModal,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match modal {
            ActiveModal::Settings => {
                self.render_settings_workbench(layout, p, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::CommandPalette => {
                self.render_command_palette_modal(p, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::SyncPreview => {
                self.render_sync_preview_modal(p, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::SkillSources => {
                self.render_skill_sources_modal(p, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::AgentBatch(agent) => self.render_agent_batch_modal(
                layout,
                p,
                *agent,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::SkillCreateOrImport => {
                self.render_skill_modal(p, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::SkillEditMeta { skill_id } => self.render_skill_edit_meta_modal(
                p,
                skill_id,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::McpEditor { editing_id } => self.render_mcp_editor_modal(
                p,
                editing_id.as_deref(),
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::ProviderEditor { editing_id } => self.render_provider_editor_modal(
                p,
                editing_id.as_deref(),
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::ModelEditor {
                provider_id,
                editing_model_id,
            } => self.render_model_editor_modal(
                p,
                provider_id,
                editing_model_id.as_deref(),
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::WorkflowEditor { editing_id } => self.render_workflow_editor_modal(
                p,
                editing_id.as_deref(),
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::WorkflowStageEditor {
                workflow_id,
                editing_index,
            } => self.render_workflow_stage_editor_modal(
                p,
                workflow_id,
                *editing_index,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::RoutingRoleEditor { editing_role } => self
                .render_routing_role_editor_modal(
                    p,
                    editing_role.as_deref(),
                    progress,
                    interactive,
                    scrim_corners,
                    cx,
                ),
            ActiveModal::RoleCandidateEditor { role_id } => self
                .render_role_candidate_editor_modal(
                    p,
                    role_id,
                    progress,
                    interactive,
                    scrim_corners,
                    cx,
                ),
            ActiveModal::AgentArgsEditor { agent } => self.render_agent_args_editor_modal(
                p,
                *agent,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::ConfirmDeleteSkill { skill_id } => self.render_confirm_delete_skill(
                p,
                skill_id,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::ConfirmDeleteMcp { server_id } => self.render_confirm_delete_mcp(
                p,
                server_id,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::ConfirmDeleteProvider { provider_id } => self
                .render_confirm_delete_provider(
                    p,
                    provider_id,
                    progress,
                    interactive,
                    scrim_corners,
                    cx,
                ),
            ActiveModal::ConfirmDeleteWorkflow { workflow_id } => self
                .render_confirm_delete_workflow(
                    p,
                    workflow_id,
                    progress,
                    interactive,
                    scrim_corners,
                    cx,
                ),
            ActiveModal::ConfirmUninstallAgent { agent } => self
                .render_confirm_uninstall_agent_modal(
                    p,
                    *agent,
                    progress,
                    interactive,
                    scrim_corners,
                    cx,
                ),
            ActiveModal::ConfirmResetAgentData { agent } => self
                .render_confirm_reset_agent_data_modal(
                    p,
                    *agent,
                    progress,
                    interactive,
                    scrim_corners,
                    cx,
                ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_agent_batch_modal(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        agent: AgentId,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (modal_width, modal_height) = layout.batch_size();
        let loc = self.ui_prefs.locale;
        let query = self
            .batch_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        let supports_skills = agent.supports_skills();
        let active_tab = if supports_skills {
            self.runtime.agent_batch_tab
        } else {
            AgentBatchTab::Mcp
        };
        let status_filter = self.runtime.agent_batch_status_filter;

        let summary = self
            .runtime
            .scan_report
            .agents
            .iter()
            .find(|a| a.agent == agent);
        let is_detected = summary.is_some_and(|s| s.detected);
        let has_backup = summary.is_some_and(|s| s.has_backup);

        // Build Skills data + 2-column grid tiles
        let total_skills = self.config.skills.len();
        let mut enabled_skills_total = 0usize;
        let mut skill_tiles: Vec<AnyElement> = Vec::new();
        if supports_skills {
            for (sid, entry) in &self.config.skills {
                let direct_on = entry.agents.contains(&agent);
                let via_universal = !direct_on
                    && is_detected
                    && entry.universal
                    && agent.supports_universal_skills();
                let effective_on = direct_on || via_universal;
                if effective_on {
                    enabled_skills_total += 1;
                }

                match status_filter {
                    SkillListFilter::All => {}
                    SkillListFilter::Enabled if !effective_on => continue,
                    SkillListFilter::Disabled if effective_on => continue,
                    _ => {}
                }

                let raw_desc = entry.description.clone().unwrap_or_else(|| {
                    loc.tr("本地 SKILL.md 技能包", "Local SKILL.md package")
                        .to_string()
                });
                if !query.is_empty()
                    && !sid.to_ascii_lowercase().contains(&query)
                    && !raw_desc.to_ascii_lowercase().contains(&query)
                {
                    continue;
                }

                let badge_opt: Option<SharedString> = if direct_on {
                    Some(loc.tr("直接挂载", "Direct").into())
                } else if via_universal {
                    Some(loc.tr("通用生效", "Universal").into())
                } else {
                    None
                };
                let sid_click = sid.clone();
                skill_tiles.push(
                    ergonomic_switch_tile(
                        p,
                        SharedString::from(format!("batch-skill-tile-{agent}-{sid}")),
                        effective_on,
                        false,
                        sid.clone(),
                        raw_desc,
                        badge_opt,
                        cx.listener(move |this, _, _, cx| {
                            this.toggle_skill_on_agent(&sid_click, agent, !direct_on, cx);
                        }),
                    )
                    .into_any_element(),
                );
            }
        }

        // Build MCP data + 2-column grid tiles
        let total_mcps = self.config.mcp_servers.len();
        let mut enabled_mcps_total = 0usize;
        let mut mcp_tiles: Vec<AnyElement> = Vec::new();
        for (mid, entry) in &self.config.mcp_servers {
            let is_on = entry.agents.contains(&agent);
            if is_on {
                enabled_mcps_total += 1;
            }
            match status_filter {
                SkillListFilter::All => {}
                SkillListFilter::Enabled if !is_on => continue,
                SkillListFilter::Disabled if is_on => continue,
                _ => {}
            }

            let sub = entry.endpoint_summary();
            let tr_label = entry.transport.display_label();
            if !query.is_empty()
                && !mid.to_ascii_lowercase().contains(&query)
                && !sub.to_ascii_lowercase().contains(&query)
                && !tr_label.to_ascii_lowercase().contains(&query)
            {
                continue;
            }
            let unsupported_sse = entry.transport == McpTransport::Sse && !agent.supports_sse();
            let mid_click = mid.clone();
            mcp_tiles.push(
                ergonomic_switch_tile(
                    p,
                    SharedString::from(format!("batch-mcp-tile-{agent}-{mid}")),
                    is_on,
                    unsupported_sse,
                    mid.clone(),
                    if unsupported_sse {
                        loc.tr("不支持旧版 SSE 传输协议", "Legacy SSE unsupported")
                            .to_string()
                    } else {
                        sub
                    },
                    Some(tr_label.into()),
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_mcp_on_agent(&mid_click, agent, !is_on, cx);
                    }),
                )
                .into_any_element(),
            );
        }

        let build_two_col_grid = |mut tiles: Vec<AnyElement>| -> gpui::Div {
            let mut grid = div().w_full().flex().flex_col().gap(ui_length(9.0));
            let mut iter = tiles.drain(..);
            while let Some(left) = iter.next() {
                let mut row = div().w_full().flex().gap(ui_length(10.0));
                row = row.child(div().flex_1().min_w_0().child(left));
                if let Some(right) = iter.next() {
                    row = row.child(div().flex_1().min_w_0().child(right));
                } else {
                    row = row.child(div().flex_1().min_w_0());
                }
                grid = grid.child(row);
            }
            grid
        };

        let status_pills: Vec<AnyElement> = SkillListFilter::ALL
            .into_iter()
            .map(|f| {
                centered_segmented_pill_item(
                    p,
                    ("agent-batch-status-pill", f.index()),
                    f.label_localized(loc),
                    status_filter == f,
                    8.0,
                    4.5,
                    11.5,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.agent_batch_status_filter = f;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let tab_pills: Vec<AnyElement> = if supports_skills {
            vec![
                segmented_pill_item_sized(
                    p,
                    "agent-batch-tab-skills",
                    format!("Skills ({enabled_skills_total}/{total_skills})"),
                    Some(IconName::FileText),
                    active_tab == AgentBatchTab::Skills,
                    None,
                    false,
                    12.0,
                    5.0,
                    12.0,
                    cx.listener(|this, _, _, cx| {
                        this.runtime.agent_batch_tab = AgentBatchTab::Skills;
                        cx.notify();
                    }),
                ),
                segmented_pill_item_sized(
                    p,
                    "agent-batch-tab-mcp",
                    format!(
                        "{} ({enabled_mcps_total}/{total_mcps})",
                        loc.tr("MCP 服务", "MCP")
                    ),
                    Some(IconName::Cpu),
                    active_tab == AgentBatchTab::Mcp,
                    None,
                    false,
                    12.0,
                    5.0,
                    12.0,
                    cx.listener(|this, _, _, cx| {
                        this.runtime.agent_batch_tab = AgentBatchTab::Mcp;
                        cx.notify();
                    }),
                ),
            ]
        } else {
            Vec::new()
        };

        let active_shown_cnt = match active_tab {
            AgentBatchTab::Skills => skill_tiles.len(),
            AgentBatchTab::Mcp => mcp_tiles.len(),
        };

        let grid_content: AnyElement = match active_tab {
            AgentBatchTab::Skills => {
                if skill_tiles.is_empty() {
                    div()
                        .w_full()
                        .py(ui_length(56.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(ui_length(12.5))
                        .text_color(p.subtle_text.to_hsla())
                        .child(if self.config.skills.is_empty() {
                            loc.tr("暂未纳管任何 Skills", "No managed Skills yet")
                        } else {
                            loc.tr(
                                "没有匹配当前筛选条件的 Skills",
                                "No Skills match the active filter",
                            )
                        })
                        .into_any_element()
                } else {
                    build_two_col_grid(skill_tiles).into_any_element()
                }
            }
            AgentBatchTab::Mcp => {
                if mcp_tiles.is_empty() {
                    div()
                        .w_full()
                        .py(ui_length(56.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(ui_length(12.5))
                        .text_color(p.subtle_text.to_hsla())
                        .child(if self.config.mcp_servers.is_empty() {
                            loc.tr("暂未纳管任何 MCP 服务", "No managed MCP servers yet")
                        } else {
                            loc.tr(
                                "没有匹配当前筛选条件的 MCP 服务",
                                "No MCP servers match the active filter",
                            )
                        })
                        .into_any_element()
                } else {
                    build_two_col_grid(mcp_tiles).into_any_element()
                }
            }
        };

        let modal_title = match loc {
            UiLocale::ZhCn => format!("{} · 配置", agent.display_name()),
            UiLocale::EnUs => format!("{} · Configure", agent.display_name()),
        };
        let modal_subtitle = match loc {
            UiLocale::ZhCn => format!("{} · 点击卡片即时开关，修改自动落盘生效", agent.subtitle()),
            UiLocale::EnUs => format!(
                "{} · Click any card to toggle in-place immediately",
                agent.subtitle()
            ),
        };

        let prog = progress.clamp(0.0, 1.0);
        let scrim_c = p.scrim.alpha(p.scrim.a * prog);
        let close_hover = p.theme_color(
            Color::hex_alpha(0x09090b, 0.06),
            Color::hex_alpha(0xffffff, 0.08),
        );

        apply_stateful_corners(div().id("modal-agent-batch-scrim"), scrim_corners)
            .max_h_full()
            .absolute()
            .inset_0()
            .p(ui_length(20.0))
            .bg(scrim_c)
            .when(interactive, |d| {
                d.occlude().on_click(cx.listener(|this, _, window, cx| {
                    this.close_modal(window, cx);
                }))
            })
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("modal-agent-batch")
                    .relative()
                    .top(ui_length((1.0 - prog) * 12.0))
                    .opacity(prog)
                    .w(ui_length(modal_width))
                    .max_w_full()
                    .max_h(ui_length(modal_height))
                    .rounded(ui_length(14.0))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_strong.to_hsla())
                    .shadow_xl()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .when(interactive, |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_, _, cx| {
                            cx.stop_propagation();
                        })
                    })
                    // 1. Header Bar
                    .child(
                        div()
                            .w_full()
                            .px(ui_length(22.0))
                            .py(ui_length(15.0))
                            .flex_none()
                            .border_b_1()
                            .border_color(p.border_subtle.to_hsla())
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(12.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(8.0))
                                            .child(status_dot(
                                                if is_detected {
                                                    p.success_bright
                                                } else {
                                                    p.subtle_text
                                                },
                                                None,
                                                false,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(ui_length(16.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(p.text.to_hsla())
                                                    .truncate()
                                                    .child(modal_title),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .truncate()
                                            .child(modal_subtitle),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(10.0))
                                    .when(supports_skills, |r| {
                                        r.child(segmented_pill_group(
                                            p,
                                            "agent-batch-tab-group",
                                            active_tab.index(),
                                            false,
                                            tab_pills,
                                        ))
                                    })
                                    .child(
                                        div()
                                            .id("modal-agent-batch-close-x")
                                            .w(ui_length(28.0))
                                            .h(ui_length(28.0))
                                            .rounded(ui_length(7.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(close_hover))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.close_modal(window, cx);
                                            }))
                                            .child(svg_icon(IconName::X, 14.5, p.muted)),
                                    ),
                            ),
                    )
                    // 2. Sticky Filter & Batch Action Toolbar
                    .child(
                        div()
                            .w_full()
                            .px(ui_length(22.0))
                            .py(ui_length(11.0))
                            .flex_none()
                            .bg(p.panel.alpha(0.55))
                            .border_b_1()
                            .border_color(p.border_subtle.to_hsla())
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(ui_length(220.0))
                                    .max_w(ui_length(340.0))
                                    .child(self.batch_search_input.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .child(segmented_pill_group(
                                        p,
                                        "agent-batch-status-group",
                                        status_filter.index(),
                                        false,
                                        status_pills,
                                    ))
                                    .when(
                                        active_tab == AgentBatchTab::Skills && total_skills > 0,
                                        |r| {
                                            r.child(button(
                                                "batch-all-skills-on",
                                                p,
                                                loc.tr("全部启用", "Enable All"),
                                                ButtonVariant::Outline,
                                                ButtonSize::Small,
                                                Some(IconName::Check),
                                                false,
                                                false,
                                                None,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.batch_toggle_all_skills_for_agent(
                                                        agent, true, cx,
                                                    );
                                                }),
                                            ))
                                            .child(button(
                                                "batch-all-skills-off",
                                                p,
                                                loc.tr("全部停用", "Disable All"),
                                                ButtonVariant::Ghost,
                                                ButtonSize::Small,
                                                None,
                                                false,
                                                enabled_skills_total == 0,
                                                None,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.batch_toggle_all_skills_for_agent(
                                                        agent, false, cx,
                                                    );
                                                }),
                                            ))
                                        },
                                    )
                                    .when(
                                        active_tab == AgentBatchTab::Mcp && total_mcps > 0,
                                        |r| {
                                            r.child(button(
                                                "batch-all-mcps-on",
                                                p,
                                                loc.tr("全部启用", "Enable All"),
                                                ButtonVariant::Outline,
                                                ButtonSize::Small,
                                                Some(IconName::Check),
                                                false,
                                                false,
                                                None,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.batch_toggle_all_mcps_for_agent(
                                                        agent, true, cx,
                                                    );
                                                }),
                                            ))
                                            .child(button(
                                                "batch-all-mcps-off",
                                                p,
                                                loc.tr("全部停用", "Disable All"),
                                                ButtonVariant::Ghost,
                                                ButtonSize::Small,
                                                None,
                                                false,
                                                enabled_mcps_total == 0,
                                                None,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.batch_toggle_all_mcps_for_agent(
                                                        agent, false, cx,
                                                    );
                                                }),
                                            ))
                                        },
                                    ),
                            ),
                    )
                    // 3. Scrollable 2-Column Asset Grid Canvas
                    .child(
                        div()
                            .id("agent-batch-modal-scroll")
                            .w_full()
                            .flex_auto()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px(ui_length(22.0))
                            .py(ui_length(16.0))
                            .child(grid_content),
                    )
                    // 4. Footer Status & Snapshot Recovery Bar
                    .child(
                        div()
                            .w_full()
                            .px(ui_length(22.0))
                            .py(ui_length(12.0))
                            .flex_none()
                            .border_t_1()
                            .border_color(p.border_subtle.to_hsla())
                            .bg(p.panel.alpha(0.45))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(12.0))
                            .child(
                                div()
                                    .text_size(ui_length(11.5))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child(match (loc, supports_skills) {
                                        (UiLocale::ZhCn, true) => format!(
                                            "当前显示 {active_shown_cnt} 项 · 已生效 {enabled_skills_total}/{total_skills} Skills · {enabled_mcps_total}/{total_mcps} MCP"
                                        ),
                                        (UiLocale::ZhCn, false) => format!(
                                            "当前显示 {active_shown_cnt} 项 · 已接入 {enabled_mcps_total}/{total_mcps} MCP（该客户端仅支持 MCP）"
                                        ),
                                        (UiLocale::EnUs, true) => format!(
                                            "Showing {active_shown_cnt} · Active: {enabled_skills_total}/{total_skills} Skills · {enabled_mcps_total}/{total_mcps} MCP"
                                        ),
                                        (UiLocale::EnUs, false) => format!(
                                            "Showing {active_shown_cnt} · Active: {enabled_mcps_total}/{total_mcps} MCP (MCP-only client)"
                                        ),
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .when(has_backup, |r| {
                                        r.child(button(
                                            "batch-restore-latest-backup",
                                            p,
                                            loc.tr("恢复最近备份", "Restore Backup"),
                                            ButtonVariant::Ghost,
                                            ButtonSize::Small,
                                            Some(IconName::History),
                                            false,
                                            false,
                                            None,
                                            cx.listener(move |this, _, _, cx| {
                                                this.restore_agent_latest_backup(agent, cx);
                                            }),
                                        ))
                                    })
                                    .child(button(
                                        "batch-modal-done-btn",
                                        p,
                                        loc.tr("完成", "Done"),
                                        ButtonVariant::Primary,
                                        ButtonSize::Small,
                                        Some(IconName::Check),
                                        false,
                                        false,
                                        None,
                                        cx.listener(|this, _, window, cx| {
                                            this.close_modal(window, cx);
                                        }),
                                    )),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_skill_modal(
        &self,
        p: &ThemePalette,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let mode = self.runtime.skill_modal_mode;
        let busy_git = self.runtime.submitting_git_import;
        let mode_pills = vec![
            segmented_pill_item_sized(
                p,
                "skill-mode-import",
                loc.tr("本地目录", "Local Folder"),
                Some(IconName::FolderOpen),
                mode == SkillModalMode::ImportLocal,
                None,
                true,
                10.0,
                5.5,
                12.2,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::ImportLocal;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
            segmented_pill_item_sized(
                p,
                "skill-mode-git",
                "Git / GitHub",
                Some(IconName::Globe),
                mode == SkillModalMode::ImportGit,
                None,
                true,
                10.0,
                5.5,
                12.2,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::ImportGit;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
            segmented_pill_item_sized(
                p,
                "skill-mode-create",
                loc.tr("新建模板", "New Template"),
                Some(IconName::Plus),
                mode == SkillModalMode::CreateNew,
                None,
                true,
                10.0,
                5.5,
                12.2,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::CreateNew;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
        ];

        let submit_label = match mode {
            SkillModalMode::ImportLocal => loc.tr("导入入库", "Import Skill"),
            SkillModalMode::ImportGit => {
                if busy_git {
                    loc.tr("正在拉取…", "Cloning…")
                } else {
                    loc.tr("拉取入库", "Clone & Import")
                }
            }
            SkillModalMode::CreateNew => loc.tr("创建技能", "Create Skill"),
        };

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(segmented_pill_group(
                p,
                "skill-modal-mode-group",
                mode.index(),
                true,
                mode_pills,
            ))
            .when(mode == SkillModalMode::ImportLocal, |col| {
                col.child(form_field(
                    p,
                    loc.tr("包含 SKILL.md 的本地目录路径", "Local folder containing SKILL.md"),
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(ui_length(8.0))
                        .child(div().flex_1().min_w_0().child(self.skill_path_input.clone()))
                        .child(button(
                            "skill-browse-dir-btn",
                            p,
                            loc.tr("浏览…", "Browse…"),
                            ButtonVariant::Outline,
                            ButtonSize::Normal,
                            Some(IconName::Folder),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                let prompt_title = this
                                    .ui_prefs
                                    .locale
                                    .tr("选择包含 SKILL.md 的技能目录", "Select Skill Folder");
                                let rx = cx.prompt_for_paths(PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some(prompt_title.into()),
                                });
                                cx.spawn(async move |view, cx| {
                                    if let Ok(Ok(Some(mut paths))) = rx.await
                                        && let Some(chosen) = paths.pop()
                                    {
                                        let _ = view.update(cx, |this, cx| {
                                            let path_str = chosen.display().to_string();
                                            this.skill_path_input.update(cx, |inp, cx| {
                                                inp.set_text(&path_str, cx);
                                            });
                                            if Path::new(&chosen).join("SKILL.md").is_file() {
                                                this.runtime.modal_error = None;
                                            }
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            }),
                        )),
                ))
                .child(form_field(
                    p,
                    loc.tr(
                        "自定义技能 ID（可选，留空自动从 SKILL.md 或目录名推导）",
                        "Custom Skill ID (optional, auto-derived when empty)",
                    ),
                    self.skill_id_input.clone(),
                ))
            })
            .when(mode == SkillModalMode::ImportGit, |col| {
                col.child(form_field(
                    p,
                    loc.tr(
                        "Git 仓库地址或 GitHub 子目录 URL（如 https://github.com/owner/repo/tree/main/skills/foo）",
                        "Git URL or GitHub tree URL (e.g. https://github.com/owner/repo/tree/main/skills/foo)",
                    ),
                    self.skill_git_url_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr(
                        "仓库内子目录路径（可选，粘贴 GitHub tree URL 时自动识别）",
                        "Subpath inside repository (optional, auto-parsed from GitHub tree URLs)",
                    ),
                    self.skill_git_subpath_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr("自定义技能 ID（可选）", "Custom Skill ID (optional)"),
                    self.skill_id_input.clone(),
                ))
            })
            .when(mode == SkillModalMode::CreateNew, |col| {
                col.child(form_field(
                    p,
                    loc.tr(
                        "技能 ID（英文、数字与连字符，如 rust-gpui-craft）",
                        "Skill ID (slug, e.g. rust-gpui-craft)",
                    ),
                    self.skill_id_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr("一句话用途简介", "One-line summary"),
                    self.skill_desc_input.clone(),
                ))
            })
            .child(form_field(
                p,
                loc.tr(
                    "标签（可选，使用逗号分隔，如 rust, gpui）",
                    "Tags (optional, comma-separated, e.g. rust, gpui)",
                ),
                self.skill_tags_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(
                div()
                    .w_full()
                    .pt(ui_length(4.0))
                    .flex()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "skill-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        busy_git,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button_with_spinner(
                        "skill-modal-submit",
                        p,
                        submit_label,
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        busy_git,
                        false,
                        busy_git,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_skill_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-skill-create-import",
            loc.tr("添加 Skill", "Add Skill"),
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                if !this.runtime.submitting_git_import {
                    this.close_modal(window, cx);
                }
            }),
        )
        .into_any_element()
    }

    fn render_skill_edit_meta_modal(
        &self,
        p: &ThemePalette,
        skill_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let sid = skill_id.to_owned();
        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(form_field(
                p,
                loc.tr(
                    "用途简介（展示在技能列表第二行）",
                    "Summary (shown on list row)",
                ),
                self.skill_desc_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("标签（以逗号分隔）", "Tags (comma-separated)"),
                self.skill_tags_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(
                div()
                    .w_full()
                    .pt(ui_length(4.0))
                    .flex()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "skill-edit-meta-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "skill-edit-meta-save",
                        p,
                        loc.tr("保存", "Save"),
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(move |this, _, window, cx| {
                            this.submit_skill_edit_meta(&sid, window, cx);
                        }),
                    )),
            );

        let title = match loc {
            UiLocale::ZhCn => format!("编辑技能 `{skill_id}`"),
            UiLocale::EnUs => format!("Edit Skill `{skill_id}`"),
        };

        modal_overlay(
            p,
            "modal-skill-edit-meta",
            title,
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_mcp_editor_modal(
        &self,
        p: &ThemePalette,
        editing_id: Option<&str>,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let is_edit = editing_id.is_some();
        let mode = if is_edit {
            McpEditorMode::Form
        } else {
            self.runtime.mcp_editor_mode
        };
        let transport = self.runtime.mcp_modal_transport;
        let transport_idx = match transport {
            McpTransport::Stdio => 0,
            McpTransport::Http => 1,
            McpTransport::Sse => 2,
        };

        let mode_pills: Vec<AnyElement> = McpEditorMode::ALL
            .into_iter()
            .map(|m| {
                segmented_pill_item_sized(
                    p,
                    ("mcp-editor-mode-pill", m.index()),
                    m.label_localized(loc),
                    Some(match m {
                        McpEditorMode::Form => IconName::Sliders,
                        McpEditorMode::PasteJson => IconName::Code,
                    }),
                    mode == m,
                    None,
                    true,
                    10.0,
                    5.0,
                    12.2,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.mcp_editor_mode = m;
                        this.runtime.modal_error = None;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let transport_pills = [
            (McpTransport::Stdio, "Stdio", 0usize),
            (McpTransport::Http, "Streamable HTTP", 1usize),
            (McpTransport::Sse, "HTTP SSE", 2usize),
        ]
        .into_iter()
        .map(|(tr_val, label, idx)| {
            segmented_pill_item_sized(
                p,
                ("mcp-tr-pill", idx),
                label,
                None,
                transport == tr_val,
                None,
                true,
                10.0,
                5.0,
                12.2,
                cx.listener(move |this, _, _, cx| {
                    this.runtime.mcp_modal_transport = tr_val;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            )
        })
        .collect();

        // Structured Key-Value Rows UI (Form Mode)
        let kv_section_label = if transport == McpTransport::Stdio {
            loc.tr(
                "环境变量（逐行管理，支持 ${env:VAR} 引用）",
                "Environment Variables (structured rows, supports ${env:VAR})",
            )
        } else {
            loc.tr(
                "HTTP 请求头（逐行管理，支持 ${env:VAR} 引用）",
                "HTTP Headers (structured rows, supports ${env:VAR})",
            )
        };

        let kv_list_els: Vec<AnyElement> = self
            .runtime
            .mcp_kv_rows
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let display_val = if row.secret {
                    mask_display_value(&row.key, &row.value, false)
                } else {
                    row.value.clone()
                };
                let is_editing_row = self.runtime.mcp_kv_editing_index == Some(idx);

                div()
                    .w_full()
                    .px(ui_length(9.0))
                    .py(ui_length(6.0))
                    .rounded(ui_length(7.0))
                    .bg(if is_editing_row {
                        p.selection
                    } else {
                        p.console_bg
                    })
                    .border_1()
                    .border_color(if is_editing_row {
                        p.accent.alpha(0.45).to_hsla()
                    } else {
                        p.border_subtle.to_hsla()
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(ui_length(11.3))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text.to_hsla())
                                    .child(row.key.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family("monospace")
                                    .text_size(ui_length(11.3))
                                    .text_color(p.muted.to_hsla())
                                    .truncate()
                                    .child(display_val),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(ui_length(4.0))
                            .child(button(
                                SharedString::from(format!("mcp-kv-secret-{idx}")),
                                p,
                                "",
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(if row.secret {
                                    IconName::EyeOff
                                } else {
                                    IconName::Eye
                                }),
                                false,
                                false,
                                Some(loc.tr("切换敏感掩码", "Toggle secret mask").into()),
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(r) = this.runtime.mcp_kv_rows.get_mut(idx) {
                                        r.secret = !r.secret;
                                        cx.notify();
                                    }
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("mcp-kv-edit-{idx}")),
                                p,
                                "",
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Edit),
                                false,
                                false,
                                Some(loc.tr("编辑此行", "Edit row").into()),
                                cx.listener(move |this, _, _, cx| {
                                    this.begin_edit_mcp_kv_row(idx, cx);
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("mcp-kv-del-{idx}")),
                                p,
                                "",
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Trash),
                                false,
                                false,
                                Some(loc.tr("删除此行", "Delete row").into()),
                                cx.listener(move |this, _, _, cx| {
                                    if idx < this.runtime.mcp_kv_rows.len() {
                                        this.runtime.mcp_kv_rows.remove(idx);
                                        if this.runtime.mcp_kv_editing_index == Some(idx) {
                                            this.runtime.mcp_kv_editing_index = None;
                                        }
                                        cx.notify();
                                    }
                                }),
                            )),
                    )
                    .into_any_element()
            })
            .collect();

        // Live preview for Paste JSON mode
        let json_raw = self.mcp_json_input.read(cx).text();
        let json_preview = if mode == McpEditorMode::PasteJson && !json_raw.trim().is_empty() {
            Some(parse_mcp_json_snippet(&json_raw))
        } else {
            None
        };

        let enable_all_detected = self.runtime.mcp_enable_all_detected;
        let draft_probing = self.runtime.mcp_draft_probing;
        let draft_probe = self.runtime.mcp_draft_probe.as_ref();

        let body = div()
            .id("mcp-editor-modal-scroll")
            .w_full()
            .max_h(ui_length(520.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .when(!is_edit, |col| {
                col.child(segmented_pill_group(
                    p,
                    "mcp-editor-mode-group",
                    mode.index(),
                    true,
                    mode_pills,
                ))
            })
            .when(mode == McpEditorMode::Form, |col| {
                col.child(form_field(
                    p,
                    loc.tr(
                        "服务标识名称（写入各客户端配置的键名）",
                        "Server ID (key written into client MCP configs)",
                    ),
                    self.mcp_id_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr("传输协议", "Transport Protocol"),
                    segmented_pill_group(
                        p,
                        "mcp-modal-transport-group",
                        transport_idx,
                        true,
                        transport_pills,
                    ),
                ))
                .when(transport == McpTransport::Stdio, |sub| {
                    sub.child(form_field(
                        p,
                        loc.tr(
                            "启动命令（如 npx、uvx 或二进制路径）",
                            "Command (e.g. npx, uvx, or binary path)",
                        ),
                        self.mcp_command_input.clone(),
                    ))
                    .child(form_field(
                        p,
                        loc.tr(
                            "启动参数（以空格分隔，如 -y @modelcontextprotocol/server-filesystem /path）",
                            "Arguments (space-separated)",
                        ),
                        self.mcp_args_input.clone(),
                    ))
                })
                .when(transport != McpTransport::Stdio, |sub| {
                    sub.child(form_field(
                        p,
                        loc.tr(
                            "服务端点 URL（如 http://127.0.0.1:8787/mcp）",
                            "Endpoint URL (e.g. http://127.0.0.1:8787/mcp)",
                        ),
                        self.mcp_url_input.clone(),
                    ))
                })
                // Structured KV Editor
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(ui_length(6.0))
                        .child(
                            div()
                                .text_size(ui_length(12.0))
                                .text_color(p.muted.to_hsla())
                                .child(kv_section_label),
                        )
                        .when(!kv_list_els.is_empty(), |kv| {
                            kv.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(4.0))
                                    .children(kv_list_els),
                            )
                        })
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(ui_length(6.0))
                                .child(
                                    div()
                                        .w(ui_length(150.0))
                                        .flex_none()
                                        .child(self.mcp_kv_key_input.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(self.mcp_kv_val_input.clone()),
                                )
                                .child(button(
                                    "mcp-kv-add-row-btn",
                                    p,
                                    if self.runtime.mcp_kv_editing_index.is_some() {
                                        loc.tr("更新", "Update")
                                    } else {
                                        loc.tr("+ 添加", "+ Add")
                                    },
                                    ButtonVariant::Outline,
                                    ButtonSize::Normal,
                                    None,
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        this.commit_mcp_kv_row(cx);
                                    }),
                                )),
                        ),
                )
                // Live Draft Handshake Probe result inside modal
                .when_some(draft_probe, |col, rep| {
                    let ok = rep.ok;
                    let text = if ok {
                        match loc {
                            UiLocale::ZhCn => format!(
                                "测试通过 · {} ms · {} 个工具（~{} Tokens）",
                                rep.latency_ms,
                                rep.tools.len(),
                                rep.estimated_tokens
                            ),
                            UiLocale::EnUs => format!(
                                "Connected · {} ms · {} tools (~{} tokens)",
                                rep.latency_ms,
                                rep.tools.len(),
                                rep.estimated_tokens
                            ),
                        }
                    } else {
                        format!(
                            "{}: {}",
                            loc.tr("测试失败", "Probe failed"),
                            rep.error.as_deref().unwrap_or("Handshake failed")
                        )
                    };
                    col.child(
                        div()
                            .w_full()
                            .px(ui_length(10.0))
                            .py(ui_length(7.0))
                            .rounded(ui_length(8.0))
                            .bg(if ok {
                                p.success_bright.alpha(0.10)
                            } else {
                                p.danger.alpha(0.10)
                            })
                            .border_1()
                            .border_color(if ok {
                                p.success_bright.alpha(0.30).to_hsla()
                            } else {
                                p.danger.alpha(0.30).to_hsla()
                            })
                            .flex()
                            .items_center()
                            .gap(ui_length(6.0))
                            .child(status_dot(
                                if ok { p.success_bright } else { p.danger },
                                None,
                                false,
                            ))
                            .child(
                                div()
                                    .text_size(ui_length(11.6))
                                    .text_color(if ok {
                                        p.text.to_hsla()
                                    } else {
                                        p.danger.to_hsla()
                                    })
                                    .child(text),
                            ),
                    )
                })
            })
            .when(mode == McpEditorMode::PasteJson, |col| {
                let mut inner = col.child(form_field(
                    p,
                    loc.tr(
                        "粘贴 MCP JSON 片段（支持 { \"mcpServers\": { ... } }、VS Code servers 或单服务对象）",
                        "Paste MCP JSON snippet ({ \"mcpServers\": { ... } }, VS Code servers, or single server object)",
                    ),
                    self.mcp_json_input.clone(),
                ));
                if let Some(res) = json_preview {
                    match res {
                        Ok(parsed_map) => {
                            let preview_rows: Vec<AnyElement> = parsed_map
                                .iter()
                                .map(|(id, entry)| {
                                    div()
                                        .w_full()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(ui_length(8.0))
                                        .child(
                                            div()
                                                .text_size(ui_length(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text.to_hsla())
                                                .child(id.clone()),
                                        )
                                        .child(
                                            div()
                                                .font_family("monospace")
                                                .text_size(ui_length(11.0))
                                                .text_color(p.muted.to_hsla())
                                                .truncate()
                                                .child(format!(
                                                    "{} · {}",
                                                    entry.transport.as_str(),
                                                    entry.endpoint_summary()
                                                )),
                                        )
                                        .into_any_element()
                                })
                                .collect();
                            inner = inner.child(
                                div()
                                    .w_full()
                                    .p(ui_length(10.0))
                                    .rounded(ui_length(9.0))
                                    .bg(p.console_bg)
                                    .border_1()
                                    .border_color(p.success_bright.alpha(0.32).to_hsla())
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(6.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(6.0))
                                            .child(status_dot(p.success_bright, None, false))
                                            .child(
                                                div()
                                                    .text_size(ui_length(11.8))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text.to_hsla())
                                                    .child(match loc {
                                                        UiLocale::ZhCn => format!(
                                                            "已识别 {} 项 MCP 服务，点击下方按钮立即导入",
                                                            preview_rows.len()
                                                        ),
                                                        UiLocale::EnUs => format!(
                                                            "Parsed {} MCP server(s) — ready to import",
                                                            preview_rows.len()
                                                        ),
                                                    }),
                                            ),
                                    )
                                    .children(preview_rows),
                            );
                        }
                        Err(err) => {
                            inner = inner.child(
                                div()
                                    .text_size(ui_length(11.6))
                                    .text_color(p.warning.to_hsla())
                                    .child(format!("{err}")),
                            );
                        }
                    }
                }
                inner
            })
            .when(!is_edit, |col| {
                col.child(
                    div()
                        .w_full()
                        .pt(ui_length(2.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(toggle_chip(
                            p,
                            "mcp-enable-all-detected-chip",
                            loc.tr(
                                "添加后立即在全部已检出客户端启用",
                                "Enable immediately on all detected clients",
                            ),
                            enable_all_detected,
                            cx.listener(|this, _, _, cx| {
                                this.runtime.mcp_enable_all_detected =
                                    !this.runtime.mcp_enable_all_detected;
                                cx.notify();
                            }),
                        )),
                )
            })
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(8.0))
                    .child(if mode == McpEditorMode::Form {
                        button_with_spinner(
                            "mcp-modal-probe-draft",
                            p,
                            if draft_probing {
                                loc.tr("测试中…", "Testing…")
                            } else {
                                loc.tr("测试握手", "Test Handshake")
                            },
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Pulse),
                            draft_probing,
                            false,
                            draft_probing,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.trigger_mcp_draft_probe(cx);
                            }),
                        )
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(button(
                                "mcp-modal-cancel",
                                p,
                                loc.tr("取消", "Cancel"),
                                ButtonVariant::Outline,
                                ButtonSize::Normal,
                                None,
                                false,
                                false,
                                None,
                                cx.listener(|this, _, window, cx| {
                                    this.close_modal(window, cx);
                                }),
                            ))
                            .child(button(
                                "mcp-modal-save",
                                p,
                                if is_edit {
                                    loc.tr("保存修改", "Save Changes")
                                } else if mode == McpEditorMode::PasteJson {
                                    loc.tr("解析并导入", "Import JSON")
                                } else {
                                    loc.tr("添加服务", "Add Server")
                                },
                                ButtonVariant::Primary,
                                ButtonSize::Normal,
                                None,
                                false,
                                false,
                                None,
                                cx.listener(|this, _, window, cx| {
                                    this.submit_mcp_modal(window, cx);
                                }),
                            )),
                    ),
            );

        modal_overlay(
            p,
            "modal-mcp-editor",
            if is_edit {
                loc.tr("编辑 MCP 服务", "Edit MCP Server")
            } else {
                loc.tr("新增 MCP 服务", "Add MCP Server")
            },
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_confirm_delete_skill(
        &self,
        p: &ThemePalette,
        skill_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let sid = skill_id.to_owned();
        let title = match loc {
            UiLocale::ZhCn => format!("移除技能 `{skill_id}`？"),
            UiLocale::EnUs => format!("Remove Skill `{skill_id}`?"),
        };
        alert_dialog_overlay(
            p,
            "alert-delete-skill",
            title,
            loc.tr(
                "将先从所有已启用的客户端 skills/ 与通用目录中卸载该技能链接，并从 Preen 统一仓库中移除。",
                "Unmounts the skill from all enabled client and universal directories and removes it from Preen's store.",
            ),
            loc.tr("取消", "Cancel"),
            loc.tr("确认移除", "Remove"),
            true,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
            cx.listener(move |this, _, window, cx| {
                this.confirm_remove_skill(&sid, window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_confirm_delete_mcp(
        &self,
        p: &ThemePalette,
        server_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let mid = server_id.to_owned();
        let title = match loc {
            UiLocale::ZhCn => format!("移除 MCP 服务 `{server_id}`？"),
            UiLocale::EnUs => format!("Remove MCP Server `{server_id}`?"),
        };
        alert_dialog_overlay(
            p,
            "alert-delete-mcp",
            title,
            loc.tr(
                "将自动从所有已启用客户端的配置文件中无损移除该托管键，其他手写配置与注释保持不变。",
                "Removes only this managed key from enabled client configs while preserving all handwritten settings and comments.",
            ),
            loc.tr("取消", "Cancel"),
            loc.tr("确认移除", "Remove"),
            true,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
            cx.listener(move |this, _, window, cx| {
                this.confirm_remove_mcp(&mid, window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_provider_editor_modal(
        &self,
        p: &ThemePalette,
        editing_id: Option<&str>,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let is_edit = editing_id.is_some();
        let win_kind = self.runtime.provider_draft_window;

        let win_pills: Vec<AnyElement> = QuotaWindowKind::ALL
            .into_iter()
            .map(|wk| {
                centered_segmented_pill_item(
                    p,
                    ("prov-modal-win-pill", wk.index()),
                    wk.label_localized(loc),
                    win_kind == wk,
                    8.0,
                    5.0,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.provider_draft_window = wk;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let cli_candidates = [
            ManagedAgentId::Codex,
            ManagedAgentId::ClaudeCode,
            ManagedAgentId::GeminiCli,
            ManagedAgentId::KimiCli,
            ManagedAgentId::Antigravity,
            ManagedAgentId::OpenCode,
            ManagedAgentId::Omp,
            ManagedAgentId::Pi,
            ManagedAgentId::QwenCode,
            ManagedAgentId::KiroCli,
            ManagedAgentId::Goose,
        ];
        let mut agent_chips: Vec<AnyElement> = Vec::new();
        for ag in cli_candidates {
            let active = self.runtime.provider_draft_agents.contains(&ag);
            agent_chips.push(
                toggle_chip(
                    p,
                    SharedString::from(format!("prov-draft-agent-{}", ag.as_str())),
                    ag.display_name(),
                    active,
                    cx.listener(move |this, _, _, cx| {
                        if this.runtime.provider_draft_agents.contains(&ag) {
                            this.runtime.provider_draft_agents.remove(&ag);
                        } else {
                            this.runtime.provider_draft_agents.insert(ag);
                        }
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(if let Some(eid) = editing_id {
                form_field(
                    p,
                    loc.tr("供应商标识（只读）", "Provider ID (read-only)"),
                    div()
                        .w_full()
                        .px(ui_length(11.0))
                        .py(ui_length(7.5))
                        .rounded(ui_length(8.0))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .font_family("monospace")
                        .text_size(ui_length(12.5))
                        .text_color(p.muted.to_hsla())
                        .child(eid.to_string()),
                )
            } else {
                form_field(
                    p,
                    loc.tr(
                        "供应商标识（英文、数字与连字符，如 my-provider）",
                        "Provider ID (slug, e.g. my-provider)",
                    ),
                    self.provider_id_input.clone(),
                )
            })
            .child(form_field(
                p,
                loc.tr("显示名称", "Display Name"),
                self.provider_name_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("额度重置窗口类型", "Quota Window Type"),
                segmented_pill_group(p, "prov-modal-win-group", win_kind.index(), true, win_pills),
            ))
            .when(win_kind == QuotaWindowKind::Rolling, |col| {
                col.child(form_field(
                    p,
                    loc.tr(
                        "滚动窗口小时数（如 5 或 24）",
                        "Rolling Window Hours (e.g. 5 or 24)",
                    ),
                    self.provider_hours_input.clone(),
                ))
            })
            .child(form_field(
                p,
                loc.tr("绑定可调用的本机 CLI 客户端", "Bound CLI Agents"),
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(ui_length(6.0))
                    .children(agent_chips),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "本地额度探针命令（可选）",
                    "Local Quota Probe Command (optional)",
                ),
                self.provider_probe_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("备注说明（可选）", "Notes (optional)"),
                self.provider_notes_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "prov-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "prov-modal-save",
                        p,
                        if is_edit {
                            loc.tr("保存修改", "Save Changes")
                        } else {
                            loc.tr("创建供应商", "Create Provider")
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_provider_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-provider-editor",
            if is_edit {
                loc.tr("编辑供应商", "Edit Provider")
            } else {
                loc.tr("新增 AI 供应商", "Add AI Provider")
            },
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_model_editor_modal(
        &self,
        p: &ThemePalette,
        provider_id: &str,
        editing_model_id: Option<&str>,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let is_edit = editing_model_id.is_some();

        let cli_candidates = [
            ManagedAgentId::Codex,
            ManagedAgentId::ClaudeCode,
            ManagedAgentId::GeminiCli,
            ManagedAgentId::KimiCli,
            ManagedAgentId::Antigravity,
            ManagedAgentId::OpenCode,
            ManagedAgentId::Omp,
            ManagedAgentId::Pi,
            ManagedAgentId::QwenCode,
            ManagedAgentId::KiroCli,
            ManagedAgentId::Goose,
        ];
        let mut agent_chips: Vec<AnyElement> = Vec::new();
        for ag in cli_candidates {
            let active = self.runtime.model_draft_agents.contains(&ag);
            agent_chips.push(
                toggle_chip(
                    p,
                    SharedString::from(format!("model-draft-agent-{}", ag.as_str())),
                    ag.display_name(),
                    active,
                    cx.listener(move |this, _, _, cx| {
                        if this.runtime.model_draft_agents.contains(&ag) {
                            this.runtime.model_draft_agents.remove(&ag);
                        } else {
                            this.runtime.model_draft_agents.insert(ag);
                        }
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.muted.to_hsla())
                    .child(match loc {
                        UiLocale::ZhCn => format!("所属供应商：`{provider_id}`"),
                        UiLocale::EnUs => format!("Parent Provider: `{provider_id}`"),
                    }),
            )
            .child(if let Some(mid) = editing_model_id {
                form_field(
                    p,
                    loc.tr("模型标识（只读）", "Model ID (read-only)"),
                    div()
                        .w_full()
                        .px(ui_length(11.0))
                        .py(ui_length(7.5))
                        .rounded(ui_length(8.0))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .font_family("monospace")
                        .text_size(ui_length(12.5))
                        .text_color(p.muted.to_hsla())
                        .child(mid.to_string()),
                )
            } else {
                form_field(
                    p,
                    loc.tr(
                        "模型标识 ID（支持 `/` 或 `:`，如 vendor/model-name）",
                        "Model ID (supports `/` or `:`, e.g. vendor/model-name)",
                    ),
                    self.model_id_input.clone(),
                )
            })
            .child(form_field(
                p,
                loc.tr("展示名称（可选）", "Display Name (optional)"),
                self.model_name_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "适用角色标签（逗号分隔，如 fast, design, code, review）",
                    "Role Tags (comma-separated, e.g. fast, design, code, review)",
                ),
                self.model_roles_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "基准权重（1–100，默认 80）",
                    "Base Priority (1–100, default 80)",
                ),
                self.model_priority_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("偏好调用客户端（可选）", "Preferred CLI Agents (optional)"),
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(ui_length(6.0))
                    .children(agent_chips),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "model-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "model-modal-save",
                        p,
                        if is_edit {
                            loc.tr("保存修改", "Save Changes")
                        } else {
                            loc.tr("添加模型", "Add Model")
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_model_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-model-editor",
            if is_edit {
                loc.tr("编辑模型配置", "Edit Model")
            } else {
                loc.tr("添加关联模型", "Add Bound Model")
            },
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_workflow_editor_modal(
        &self,
        p: &ThemePalette,
        editing_id: Option<&str>,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let is_edit = editing_id.is_some();

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(if let Some(wid) = editing_id {
                form_field(
                    p,
                    loc.tr("工作流标识（只读）", "Workflow ID (read-only)"),
                    div()
                        .w_full()
                        .px(ui_length(11.0))
                        .py(ui_length(7.5))
                        .rounded(ui_length(8.0))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .font_family("monospace")
                        .text_size(ui_length(12.5))
                        .text_color(p.muted.to_hsla())
                        .child(wid.to_string()),
                )
            } else {
                form_field(
                    p,
                    loc.tr(
                        "工作流标识（对应客户端触发命令 `/flow-<id>`）",
                        "Workflow ID (maps to `/flow-<id>` trigger)",
                    ),
                    self.workflow_id_input.clone(),
                )
            })
            .child(form_field(
                p,
                loc.tr("工作流名称", "Workflow Name"),
                self.workflow_name_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("场景与目标说明", "Description"),
                self.workflow_desc_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("标签（逗号分隔，可选）", "Tags (comma-separated, optional)"),
                self.workflow_tags_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "wf-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "wf-modal-save",
                        p,
                        if is_edit {
                            loc.tr("保存修改", "Save Changes")
                        } else {
                            loc.tr("创建工作流", "Create Workflow")
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_workflow_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-workflow-editor",
            if is_edit {
                loc.tr("编辑工作流信息", "Edit Workflow")
            } else {
                loc.tr("新建阶段工作流", "New Stage Workflow")
            },
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_workflow_stage_editor_modal(
        &self,
        p: &ThemePalette,
        workflow_id: &str,
        editing_index: Option<usize>,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let is_edit = editing_index.is_some();
        let st_kind = self.runtime.stage_draft_kind;

        let kind_pills: Vec<AnyElement> = WorkflowStageKind::ALL
            .into_iter()
            .map(|k| {
                centered_segmented_pill_item(
                    p,
                    ("stage-modal-kind-pill", k.index()),
                    k.label_localized(loc),
                    st_kind == k,
                    6.0,
                    4.5,
                    11.8,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.stage_draft_kind = k;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let pinned_agent = self.runtime.stage_draft_pinned_agent;
        let mut pin_chips: Vec<AnyElement> = vec![
            toggle_chip(
                p,
                "stage-pin-none",
                loc.tr("按角色动态选路", "Dynamic Role"),
                pinned_agent.is_none(),
                cx.listener(|this, _, _, cx| {
                    this.runtime.stage_draft_pinned_agent = None;
                    cx.notify();
                }),
            )
            .into_any_element(),
        ];
        for ag in [
            ManagedAgentId::Codex,
            ManagedAgentId::ClaudeCode,
            ManagedAgentId::GeminiCli,
            ManagedAgentId::KimiCli,
            ManagedAgentId::Antigravity,
            ManagedAgentId::OpenCode,
            ManagedAgentId::Omp,
        ] {
            pin_chips.push(
                toggle_chip(
                    p,
                    SharedString::from(format!("stage-pin-{}", ag.as_str())),
                    ag.display_name(),
                    pinned_agent == Some(ag),
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.stage_draft_pinned_agent = Some(ag);
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(10.0))
            .child(
                div()
                    .text_size(ui_length(11.8))
                    .text_color(p.muted.to_hsla())
                    .child(match loc {
                        UiLocale::ZhCn => format!("所属工作流：`{workflow_id}`"),
                        UiLocale::EnUs => format!("Workflow: `{workflow_id}`"),
                    }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(ui_length(10.0))
                    .child(div().flex_1().min_w_0().child(form_field(
                        p,
                        loc.tr("阶段 ID（如 step-1）", "Stage ID"),
                        self.stage_id_input.clone(),
                    )))
                    .child(div().flex_1().min_w_0().child(form_field(
                        p,
                        loc.tr("阶段标题", "Stage Title"),
                        self.stage_title_input.clone(),
                    ))),
            )
            .child(form_field(
                p,
                loc.tr("阶段节点类型", "Stage Type"),
                segmented_pill_group(
                    p,
                    "stage-modal-kind-group",
                    st_kind.index(),
                    true,
                    kind_pills,
                ),
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(ui_length(10.0))
                    .child(div().flex_1().min_w_0().child(form_field(
                        p,
                        loc.tr("语义路由角色（可选）", "Routing Role (optional)"),
                        self.stage_role_input.clone(),
                    )))
                    .child(div().flex_1().min_w_0().child(form_field(
                        p,
                        loc.tr("固定模型 ID（可选）", "Pinned Model (optional)"),
                        self.stage_pinned_model_input.clone(),
                    ))),
            )
            .child(form_field(
                p,
                loc.tr("执行客户端策略", "Target Agent Policy"),
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(ui_length(6.0))
                    .children(pin_chips),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "执行指令（支持 {{task}} 与 {{slug}}）",
                    "Instruction (supports {{task}} & {{slug}})",
                ),
                self.stage_instruction_input.clone(),
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(ui_length(10.0))
                    .child(div().flex_1().min_w_0().child(form_field(
                        p,
                        loc.tr(
                            "前置产物路径（逗号分隔，可选）",
                            "Required Inputs (optional)",
                        ),
                        self.stage_inputs_input.clone(),
                    )))
                    .child(div().flex_1().min_w_0().child(form_field(
                        p,
                        loc.tr(
                            "期望输出产物路径（逗号分隔，可选）",
                            "Expected Outputs (optional)",
                        ),
                        self.stage_outputs_input.clone(),
                    ))),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(ui_length(10.0))
                    .child(div().flex_1().min_w_0().child(form_field(
                        p,
                        loc.tr(
                            "验证门禁命令（如 cargo test，可选）",
                            "Verify Command (optional)",
                        ),
                        self.stage_check_cmd_input.clone(),
                    )))
                    .child(div().w(ui_length(150.0)).flex_none().child(form_field(
                        p,
                        loc.tr("失败回跳阶段 ID", "On-Fail Goto ID"),
                        self.stage_fail_goto_input.clone(),
                    )))
                    .child(div().w(ui_length(74.0)).flex_none().child(form_field(
                        p,
                        loc.tr("重试上限", "Max Retries"),
                        self.stage_retries_input.clone(),
                    ))),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(ui_length(8.0))
                    .child(toggle_chip(
                        p,
                        "stage-draft-worktree-chip",
                        loc.tr("启用 Git Worktree 隔离", "Git Worktree Isolation"),
                        self.runtime.stage_draft_worktree,
                        cx.listener(|this, _, _, cx| {
                            this.runtime.stage_draft_worktree = !this.runtime.stage_draft_worktree;
                            cx.notify();
                        }),
                    )),
            )
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "stage-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "stage-modal-save",
                        p,
                        if is_edit {
                            loc.tr("保存阶段", "Save Stage")
                        } else {
                            loc.tr("添加阶段", "Add Stage")
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_workflow_stage_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-workflow-stage-editor",
            if is_edit {
                loc.tr("编辑工作流阶段", "Edit Workflow Stage")
            } else {
                loc.tr("添加工作流阶段", "Add Workflow Stage")
            },
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_routing_role_editor_modal(
        &self,
        p: &ThemePalette,
        editing_role: Option<&str>,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let is_edit = editing_role.is_some();

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(if let Some(rid) = editing_role {
                form_field(
                    p,
                    loc.tr("角色标识（只读）", "Role ID (read-only)"),
                    div()
                        .w_full()
                        .px(ui_length(11.0))
                        .py(ui_length(7.5))
                        .rounded(ui_length(8.0))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .font_family("monospace")
                        .text_size(ui_length(12.5))
                        .text_color(p.muted.to_hsla())
                        .child(rid.to_string()),
                )
            } else {
                form_field(
                    p,
                    loc.tr(
                        "角色标识（如 fast, design, code, review）",
                        "Role ID (e.g. fast, design, code, review)",
                    ),
                    self.role_id_input.clone(),
                )
            })
            .child(form_field(
                p,
                loc.tr("角色职责描述", "Role Description"),
                self.role_desc_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "意图匹配关键词（逗号分隔，可选）",
                    "Intent Keywords (comma-separated, optional)",
                ),
                self.role_intents_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "role-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "role-modal-save",
                        p,
                        if is_edit {
                            loc.tr("保存修改", "Save Changes")
                        } else {
                            loc.tr("创建角色", "Create Role")
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_routing_role_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-routing-role-editor",
            if is_edit {
                loc.tr("编辑路由角色", "Edit Routing Role")
            } else {
                loc.tr("新增语义路由角色", "Add Routing Role")
            },
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_role_candidate_editor_modal(
        &self,
        p: &ThemePalette,
        role_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let selected_agent = self.runtime.candidate_draft_agent;

        let mut agent_chips: Vec<AnyElement> = Vec::new();
        for ag in [
            ManagedAgentId::Codex,
            ManagedAgentId::ClaudeCode,
            ManagedAgentId::GeminiCli,
            ManagedAgentId::KimiCli,
            ManagedAgentId::Antigravity,
            ManagedAgentId::OpenCode,
            ManagedAgentId::Omp,
            ManagedAgentId::Pi,
            ManagedAgentId::QwenCode,
            ManagedAgentId::KiroCli,
            ManagedAgentId::Goose,
        ] {
            agent_chips.push(
                toggle_chip(
                    p,
                    SharedString::from(format!("cand-draft-agent-{}", ag.as_str())),
                    ag.display_name(),
                    selected_agent == ag,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.candidate_draft_agent = ag;
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.muted.to_hsla())
                    .child(match loc {
                        UiLocale::ZhCn => format!("目标角色：`{role_id}`"),
                        UiLocale::EnUs => format!("Target Role: `{role_id}`"),
                    }),
            )
            .child(form_field(
                p,
                loc.tr("调用客户端", "Target CLI Agent"),
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(ui_length(6.0))
                    .children(agent_chips),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "指定模型 ID（可选，留空使用客户端默认模型）",
                    "Model ID (optional)",
                ),
                self.cand_model_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "关联供应商 ID（可选，绑定后联动该供应商额度与冷却避让）",
                    "Provider ID (optional, links quota & cooldown status)",
                ),
                self.cand_provider_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "cand-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "cand-modal-save",
                        p,
                        loc.tr("添加候选规则", "Add Candidate"),
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_role_candidate_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-role-candidate-editor",
            loc.tr("添加角色候选规则", "Add Role Candidate Rule"),
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_agent_args_editor_modal(
        &self,
        p: &ThemePalette,
        agent: ManagedAgentId,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let mut agent_chips: Vec<AnyElement> = Vec::new();
        for &ag in ManagedAgentId::ALL {
            agent_chips.push(
                toggle_chip(
                    p,
                    SharedString::from(format!("agent-args-chip-{}", ag.as_str())),
                    ag.display_name(),
                    agent == ag,
                    cx.listener(move |this, _, _, cx| {
                        this.select_agent_args_target(ag, cx);
                    }),
                )
                .into_any_element(),
            );
        }
        let saved_json = self
            .config
            .routing
            .agent_args
            .get(&agent)
            .and_then(|args| serde_json::to_string(args).ok())
            .unwrap_or_else(|| "[]".to_string());

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(
                div()
                    .w_full()
                    .p(ui_length(10.0))
                    .rounded(ui_length(8.0))
                    .bg(p.panel)
                    .text_size(ui_length(12.0))
                    .text_color(p.muted.to_hsla())
                    .child(loc.tr(
                        "跨角色全局生效：参数绑定到具体 Agent，对它在所有路由角色、降级候选及固定阶段中的派发统一生效，与候选规则相互独立。宿主按 argv 原样传入，Preen 不内置任何权限参数。",
                        "Global across roles: bound to the Agent itself and applied to its dispatch in every routing role, fallback candidate, and pinned stage — independent of candidate rules. The host passes each item as argv; Preen adds no built-in permission flags.",
                    )),
            )
            .child(form_field(
                p,
                loc.tr(
                    "选择 Agent（独立配置，无需添加候选）",
                    "Target Agent (standalone, no candidate required)",
                ),
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(ui_length(6.0))
                    .children(agent_chips),
            ))
            .child(form_field(
                p,
                loc.tr(
                    "全局启动参数（JSON 字符串数组）",
                    "Global Launch Args (JSON string array)",
                ),
                self.agent_args_input.clone(),
            ))
            .child(
                div()
                    .w_full()
                    .text_size(ui_length(11.5))
                    .text_color(p.muted.to_hsla())
                    .child(match loc {
                        UiLocale::ZhCn => {
                            format!("当前已保存：`{saved_json}`（示例：`[\"--auto\"]`，空数组 `[]` 表示清除）")
                        }
                        UiLocale::EnUs => format!(
                            "Currently saved: `{saved_json}` (example: `[\"--auto\"]`; empty `[]` clears)"
                        ),
                    }),
            )
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(2.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "agent-args-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "agent-args-modal-clear",
                        p,
                        loc.tr("清空", "Clear"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        Some(IconName::Trash),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.clear_agent_args_modal(window, cx);
                        }),
                    ))
                    .child(button(
                        "agent-args-modal-save",
                        p,
                        loc.tr("保存", "Save"),
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_agent_args_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-agent-args-editor",
            loc.tr("Agent 全局启动参数", "Agent Global Launch Args"),
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_confirm_delete_provider(
        &self,
        p: &ThemePalette,
        provider_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let pid = provider_id.to_owned();
        let title = match loc {
            UiLocale::ZhCn => format!("移除供应商 `{provider_id}`？"),
            UiLocale::EnUs => format!("Remove Provider `{provider_id}`?"),
        };
        alert_dialog_overlay(
            p,
            "alert-delete-provider",
            title,
            loc.tr(
                "将移除该供应商及挂载在其名下的所有关联模型配置。",
                "Removes this provider and all models bound to it.",
            ),
            loc.tr("取消", "Cancel"),
            loc.tr("确认移除", "Remove"),
            true,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
            cx.listener(move |this, _, window, cx| {
                this.confirm_remove_provider(&pid, window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_confirm_delete_workflow(
        &self,
        p: &ThemePalette,
        workflow_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let wid = workflow_id.to_owned();
        let title = match loc {
            UiLocale::ZhCn => format!("移除工作流 `{workflow_id}`？"),
            UiLocale::EnUs => format!("Remove Workflow `{workflow_id}`?"),
        };
        alert_dialog_overlay(
            p,
            "alert-delete-workflow",
            title,
            loc.tr(
                "将先从所有已挂载客户端卸载 `/flow-` 触发入口，并移除该工作流配置。",
                "Unmounts compiled triggers from all clients and deletes this workflow.",
            ),
            loc.tr("取消", "Cancel"),
            loc.tr("确认移除", "Remove"),
            true,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
            cx.listener(move |this, _, window, cx| {
                this.confirm_remove_workflow(&wid, window, cx);
            }),
        )
        .into_any_element()
    }
}

pub(super) fn form_field(
    p: &ThemePalette,
    label: &'static str,
    control: impl IntoElement,
) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(ui_length(5.0))
        .child(
            div()
                .text_size(ui_length(12.0))
                .text_color(p.muted.to_hsla())
                .child(label),
        )
        .child(control)
}
