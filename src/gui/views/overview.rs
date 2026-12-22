//! View 1: Overview (`总览`) — Amethyst-glow Auto-Configure Hero, flat optical-aligned KPI strip,
//! First-Run Onboarding strip, Detected-first 2-column AI Client cards (with drift/parse/token
//! health), and collapsible Other Supported Clients grid scaling cleanly to all 16 adapters.

use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, button, button_with_spinner, hero_card_with_glow,
        inline_kpi_strip, status_dot, surface_card, surface_card_stretch,
    },
    icons::svg_icon,
    motion::{DURATION_FAST, animated_collapse},
    ui_length,
};

use crate::{
    core::{
        apply::AgentScanSummary,
        model::{AgentId, DetectionStatus},
    },
    gui::{
        state::{PrimaryView, UiLocale},
        views::PreenAppView,
    },
};

impl PreenAppView {
    pub(super) fn render_overview_view(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        glow_time: Option<f32>,
        _pulse: Option<f32>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let loc = self.ui_prefs.locale;
        let skill_count = self.config.skills.len();
        let mcp_count = self.config.mcp_servers.len();
        let detected_agents = self
            .runtime
            .scan_report
            .agents
            .iter()
            .filter(|a| a.detected)
            .count();
        let pending_attention = self.runtime.scan_report.pending_attention_count();
        let is_first_run = skill_count == 0 && mcp_count == 0;
        let busy = self.runtime.syncing_background;

        let metrics: Vec<(SharedString, SharedString)> = vec![
            (
                skill_count.to_string().into(),
                loc.tr("已纳管 Skills", "Managed Skills").into(),
            ),
            (
                mcp_count.to_string().into(),
                loc.tr("已纳管 MCP", "Managed MCPs").into(),
            ),
            (
                format!("{detected_agents}/{}", AgentId::ALL.len()).into(),
                loc.tr("已就绪客户端", "Clients Ready").into(),
            ),
            (
                pending_attention.to_string().into(),
                loc.tr("待处理 / 未纳管", "Needs Attention").into(),
            ),
        ];

        let auto_btn_label = if busy {
            loc.tr("同步中…", "Syncing…").to_string()
        } else if pending_attention > 0 {
            match loc {
                UiLocale::ZhCn => format!("一键同步 ({pending_attention})"),
                UiLocale::EnUs => format!("Quick Sync ({pending_attention})"),
            }
        } else {
            loc.tr("一键同步", "Quick Sync").to_string()
        };

        let hero_inner = div()
            .w_full()
            .p(ui_length(22.0))
            .flex()
            .flex_col()
            .gap(ui_length(18.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_length(20.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.text.to_hsla())
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(loc.tr(
                                "本地 Skills 与 MCP 服务集中管理",
                                "Unified Local Skills & MCP Hub",
                            )),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(button_with_spinner(
                                "hero-auto-configure-btn",
                                p,
                                auto_btn_label,
                                if pending_attention > 0 || is_first_run {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Outline
                                },
                                ButtonSize::Small,
                                Some(IconName::Flow),
                                busy,
                                false,
                                busy,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.open_sync_preview_modal(false, cx);
                                }),
                            ))
                            .child(button_with_spinner(
                                "hero-rescan-agents",
                                p,
                                loc.tr("重新扫描", "Rescan"),
                                if pending_attention == 0 && !is_first_run {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Outline
                                },
                                ButtonSize::Small,
                                Some(IconName::Refresh),
                                busy,
                                false,
                                busy,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.refresh_host_scan_async(true, cx);
                                }),
                            )),
                    ),
            )
            .child(inline_kpi_strip(p, &metrics));

        // Partition detected vs undetected clients so all 16 clients remain crisp and scannable
        let detected_summaries: Vec<AgentScanSummary> = self
            .runtime
            .scan_report
            .agents
            .iter()
            .filter(|a| a.detected)
            .cloned()
            .collect();
        let undetected_summaries: Vec<AgentScanSummary> = self
            .runtime
            .scan_report
            .agents
            .iter()
            .filter(|a| !a.detected)
            .cloned()
            .collect();

        let detected_grid = self.render_agent_card_grid(layout, p, &detected_summaries, cx);
        let undetected_grid = self.render_agent_card_grid(layout, p, &undetected_summaries, cx);
        let show_undetected = self.runtime.show_undetected_agents;
        let undetected_cnt = undetected_summaries.len();

        let toggle_other_label = match (loc, show_undetected) {
            (UiLocale::ZhCn, false) => format!("展开其余 {undetected_cnt} 款未检出客户端"),
            (UiLocale::ZhCn, true) => format!("收起 {undetected_cnt} 款未检出客户端"),
            (UiLocale::EnUs, false) => format!("Show {undetected_cnt} other supported clients"),
            (UiLocale::EnUs, true) => format!("Hide {undetected_cnt} other supported clients"),
        };

        let inner_content = div()
            .w_full()
            .py(ui_length(24.0))
            .px(ui_length(layout.canvas_padding()))
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            .child(hero_card_with_glow(p, glow_time, true, 15.0, hero_inner))
            .when(is_first_run, |col| {
                col.child(self.render_first_run_onboarding_card(p, &detected_summaries, cx))
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(
                                div()
                                    .text_size(ui_length(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text.to_hsla())
                                    .child(match loc {
                                        UiLocale::ZhCn => {
                                            format!("已检出客户端（{}）", detected_summaries.len())
                                        }
                                        UiLocale::EnUs => {
                                            format!("Detected Clients ({})", detected_summaries.len())
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .text_size(ui_length(12.0))
                            .text_color(p.subtle_text.to_hsla())
                            .child(loc.tr(
                                "点击「配置」批量开关该客户端全部资产，或点击胶囊直达编辑",
                                "Click Configure to batch-toggle assets, or click any pill to jump straight to it",
                            )),
                    ),
            )
            .child(if detected_summaries.is_empty() {
                surface_card(
                    p,
                    14.0,
                    p.border_subtle,
                    div()
                        .w_full()
                        .p(ui_length(20.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(ui_length(12.0))
                        .child(
                            div()
                                .text_size(ui_length(12.5))
                                .text_color(p.muted.to_hsla())
                                .child(loc.tr(
                                    "当前未在本机检测到已安装的 AI 客户端，你仍可展开下方列表预配置任意客户端。",
                                    "No installed AI clients detected on this host yet. Expand the list below to pre-configure any client.",
                                )),
                        ),
                )
                .into_any_element()
            } else {
                detected_grid.into_any_element()
            })
            .when(!undetected_summaries.is_empty(), |col| {
                col.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(ui_length(12.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(button(
                                    "overview-toggle-undetected-agents",
                                    p,
                                    toggle_other_label,
                                    ButtonVariant::Ghost,
                                    ButtonSize::Small,
                                    Some(if show_undetected {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    }),
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        this.runtime.show_undetected_agents =
                                            !this.runtime.show_undetected_agents;
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(animated_collapse(
                            "overview-undetected-agents-collapse",
                            show_undetected,
                            DURATION_FAST,
                            undetected_grid,
                        )),
                )
            });

        div()
            .id("preen-overview-scroll")
            .size_full()
            .overflow_y_scroll()
            .child(inner_content)
    }

    fn render_first_run_onboarding_card(
        &self,
        p: &ThemePalette,
        detected: &[AgentScanSummary],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let loc = self.ui_prefs.locale;
        let detected_chips: Vec<AnyElement> = detected
            .iter()
            .take(8)
            .map(|a| {
                div()
                    .px(ui_length(8.5))
                    .py(ui_length(3.5))
                    .rounded(ui_length(6.5))
                    .bg(p.secondary)
                    .border_1()
                    .border_color(p.border_subtle.to_hsla())
                    .flex()
                    .items_center()
                    .gap(ui_length(5.0))
                    .child(status_dot(p.success_bright, None, false))
                    .child(
                        div()
                            .text_size(ui_length(11.5))
                            .text_color(p.text.to_hsla())
                            .child(a.display_name),
                    )
                    .into_any_element()
            })
            .collect();

        let body = div()
            .w_full()
            .p(ui_length(18.0))
            .flex()
            .flex_col()
            .gap(ui_length(14.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(ui_length(4.0))
                    .child(
                        div()
                            .text_size(ui_length(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text.to_hsla())
                            .child(loc.tr("快速开始 · 3 步完成多端托管", "Quick Start · Ready in 3 Steps")),
                    )
                    .child(
                        div()
                            .text_size(ui_length(12.2))
                            .text_color(p.muted.to_hsla())
                            .child(loc.tr(
                                "一键从已检出的客户端导入现有 Skills 与 MCP 服务，或直接添加新技能 / 粘贴 JSON 配置。",
                                "Auto-import existing Skills & MCP configs from detected clients in 1 click, or add a new Skill / paste MCP JSON.",
                            )),
                    ),
            )
            .when(!detected_chips.is_empty(), |col| {
                col.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(ui_length(6.0))
                        .children(detected_chips),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(ui_length(8.0))
                    .child(button(
                        "onboard-auto-config",
                        p,
                        loc.tr("一键扫描并自动配置", "Auto-Discover & Configure"),
                        ButtonVariant::Primary,
                        ButtonSize::Small,
                        Some(IconName::Flow),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.open_sync_preview_modal(false, cx);
                        }),
                    ))
                    .child(button(
                        "onboard-add-skill",
                        p,
                        loc.tr("添加 Skill", "Add Skill"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::FileText),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.open_skill_create_modal(cx);
                        }),
                    ))
                    .child(button(
                        "onboard-paste-mcp",
                        p,
                        loc.tr("粘贴 MCP JSON", "Paste MCP JSON"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Code),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.open_mcp_editor(None, true, cx);
                        }),
                    )),
            );

        surface_card(p, 14.0, p.accent.alpha(0.32), body)
    }

    fn render_agent_card_grid(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        summaries: &[AgentScanSummary],
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut grid = div().w_full().flex().flex_col().gap(ui_length(14.0));
        let cols = layout.overview_columns(summaries.len());
        for pair in summaries.chunks(cols) {
            let mut row = div().w_full().flex().gap(ui_length(14.0));
            for summary in pair {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.render_host_agent_card(p, summary, cx)),
                );
            }
            for _ in 0..crate::gui::shell::empty_slots(cols, pair.len()) {
                row = row.child(div().flex_1().min_w_0());
            }
            grid = grid.child(row);
        }
        grid
    }

    fn render_host_agent_card(
        &self,
        p: &ThemePalette,
        summary: &AgentScanSummary,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let loc = self.ui_prefs.locale;
        let agent = summary.agent;
        let unmanaged_count = summary.unmanaged_skills.len() + summary.unmanaged_mcps.len();
        let drift_count = summary.drifted_skills.len() + summary.drifted_mcps.len();
        let has_parse_error = summary.parse_error.is_some();

        let (dot_color, status_text) = if has_parse_error {
            (p.danger, loc.tr("配置异常", "Parse Error"))
        } else if drift_count > 0 {
            (p.warning, loc.tr("待同步", "Drifted"))
        } else {
            match summary.detection_status {
                DetectionStatus::Configured => (p.success_bright, loc.tr("已配置", "Configured")),
                DetectionStatus::Installed => (p.accent, loc.tr("已安装", "Installed")),
                DetectionStatus::NotFound => (p.subtle_text, loc.tr("未检出", "Not Found")),
            }
        };

        let active_skills: Vec<String> = self
            .config
            .skills
            .iter()
            .filter(|(_, e)| {
                e.agents.contains(&agent)
                    || (summary.detected && e.universal && agent.supports_universal_skills())
            })
            .map(|(id, _)| id.clone())
            .collect();
        let active_mcps: Vec<String> = self
            .config
            .mcp_servers
            .iter()
            .filter(|(_, e)| e.agents.contains(&agent))
            .map(|(id, _)| id.clone())
            .collect();

        // Sum probed context token budget for active MCP servers on this client
        let est_tokens: usize = active_mcps
            .iter()
            .filter_map(|id| self.runtime.probe_reports.get(id))
            .filter(|r| r.ok)
            .map(|r| r.estimated_tokens)
            .sum();

        let mut pill_items: Vec<AnyElement> = Vec::new();
        for skill_id in active_skills.iter().take(3) {
            let sid = skill_id.clone();
            let hover_bg = p.elevated;
            let pill_bg = p.secondary;
            let border_c = p.border_subtle;
            let fg = p.text;
            let muted = p.muted;
            pill_items.push(
                div()
                    .id(SharedString::from(format!(
                        "agent-skill-jump-{agent}-{sid}"
                    )))
                    .px(ui_length(8.5))
                    .py(ui_length(3.5))
                    .rounded(ui_length(6.5))
                    .bg(pill_bg)
                    .border_1()
                    .border_color(border_c.to_hsla())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_view = PrimaryView::Skills;
                        this.runtime.selected_skill = Some(sid.clone());
                        this.runtime.selected_external_skill = None;
                        cx.notify();
                    }))
                    .flex()
                    .items_center()
                    .gap(ui_length(5.0))
                    .child(svg_icon(IconName::FileText, 11.5, muted))
                    .child(
                        div()
                            .text_size(ui_length(11.5))
                            .text_color(fg.to_hsla())
                            .child(skill_id.clone()),
                    )
                    .into_any_element(),
            );
        }
        for mcp_id in active_mcps.iter().take(3) {
            let mid = mcp_id.clone();
            let hover_bg = p.elevated;
            let pill_bg = p.secondary;
            let border_c = p.border_subtle;
            let fg = p.text;
            let accent = p.accent;
            pill_items.push(
                div()
                    .id(SharedString::from(format!("agent-mcp-jump-{agent}-{mid}")))
                    .px(ui_length(8.5))
                    .py(ui_length(3.5))
                    .rounded(ui_length(6.5))
                    .bg(pill_bg)
                    .border_1()
                    .border_color(border_c.to_hsla())
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_view = PrimaryView::Mcp;
                        this.runtime.selected_mcp = Some(mid.clone());
                        cx.notify();
                    }))
                    .flex()
                    .items_center()
                    .gap(ui_length(5.0))
                    .child(svg_icon(IconName::Cpu, 11.5, accent))
                    .child(
                        div()
                            .text_size(ui_length(11.5))
                            .text_color(fg.to_hsla())
                            .child(mcp_id.clone()),
                    )
                    .into_any_element(),
            );
        }
        let hidden_more =
            (active_skills.len() + active_mcps.len()).saturating_sub(pill_items.len());
        if hidden_more > 0 {
            pill_items.push(
                div()
                    .px(ui_length(7.0))
                    .py(ui_length(3.5))
                    .text_size(ui_length(11.5))
                    .text_color(p.subtle_text.to_hsla())
                    .child(format!("+{hidden_more}"))
                    .into_any_element(),
            );
        }

        let count_line = if !agent.supports_skills() {
            match loc {
                UiLocale::ZhCn => format!("{} 项 MCP · 仅支持 MCP", active_mcps.len()),
                UiLocale::EnUs => format!("{} MCP · MCP only", active_mcps.len()),
            }
        } else {
            match loc {
                UiLocale::ZhCn => {
                    format!(
                        "{} 项 Skills · {} 项 MCP",
                        active_skills.len(),
                        active_mcps.len()
                    )
                }
                UiLocale::EnUs => {
                    format!("{} Skills · {} MCP", active_skills.len(), active_mcps.len())
                }
            }
        };

        let body = div()
            .w_full()
            .p(ui_length(18.0))
            .flex()
            .flex_col()
            .justify_between()
            .gap(ui_length(12.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(ui_length(12.0))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(ui_length(4.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text.to_hsla())
                                            .child(summary.display_name),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(5.0))
                                            .child(status_dot(dot_color, None, false))
                                            .child(
                                                div()
                                                    .text_size(ui_length(11.5))
                                                    .text_color(p.muted.to_hsla())
                                                    .child(status_text),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(12.0))
                                            .text_color(p.muted.to_hsla())
                                            .child(count_line),
                                    )
                                    .when(est_tokens > 0, |r| {
                                        r.child(
                                            div()
                                                .font_family("monospace")
                                                .text_size(ui_length(10.8))
                                                .text_color(p.subtle_text.to_hsla())
                                                .child(format!("~{est_tokens} tok")),
                                        )
                                    }),
                            ),
                    )
                    .child(button(
                        SharedString::from(format!("agent-batch-open-{}", agent.as_str())),
                        p,
                        loc.tr("配置", "Configure"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Sliders),
                        false,
                        false,
                        None,
                        cx.listener(move |this, _, window, cx| {
                            this.open_agent_batch_modal(agent, window, cx);
                        }),
                    )),
            )
            .child(if pill_items.is_empty() {
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.subtle_text.to_hsla())
                    .child(loc.tr(
                        "暂未在此客户端启用托管资产",
                        "No managed assets enabled yet",
                    ))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .gap(ui_length(6.0))
                    .children(pill_items)
                    .into_any_element()
            })
            .when_some(summary.parse_error.clone(), |col, err| {
                col.child(
                    div()
                        .w_full()
                        .pt(ui_length(8.0))
                        .border_t_1()
                        .border_color(p.border_subtle.to_hsla())
                        .text_size(ui_length(11.3))
                        .text_color(p.danger.to_hsla())
                        .truncate()
                        .child(format!("{}: {err}", loc.tr("解析异常", "Parse error"))),
                )
            })
            .when(unmanaged_count > 0 || drift_count > 0, |col| {
                let attention_msg = match (unmanaged_count > 0, drift_count > 0, loc) {
                    (true, true, UiLocale::ZhCn) => {
                        format!("{unmanaged_count} 项外部未纳管 · {drift_count} 项偏移")
                    }
                    (true, false, UiLocale::ZhCn) => {
                        format!("发现 {unmanaged_count} 项外部未纳管条目")
                    }
                    (false, true, UiLocale::ZhCn) => {
                        format!("检测到 {drift_count} 项挂载或配置偏移")
                    }
                    (true, true, UiLocale::EnUs) => {
                        format!("{unmanaged_count} unmanaged · {drift_count} drifted")
                    }
                    (true, false, UiLocale::EnUs) => {
                        if unmanaged_count == 1 {
                            "1 external unmanaged item".to_string()
                        } else {
                            format!("{unmanaged_count} external unmanaged items")
                        }
                    }
                    (false, true, UiLocale::EnUs) => {
                        if drift_count == 1 {
                            "1 drifted item".to_string()
                        } else {
                            format!("{drift_count} drifted items")
                        }
                    }
                    (false, false, _) => String::new(),
                };
                col.child(
                    div()
                        .w_full()
                        .pt(ui_length(10.0))
                        .border_t_1()
                        .border_color(p.border_subtle.to_hsla())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(ui_length(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_length(6.0))
                                .child(status_dot(p.warning, None, false))
                                .child(
                                    div()
                                        .text_size(ui_length(11.8))
                                        .text_color(p.muted.to_hsla())
                                        .child(attention_msg),
                                ),
                        )
                        .child(if unmanaged_count > 0 {
                            button(
                                SharedString::from(format!(
                                    "agent-import-unmanaged-{}",
                                    agent.as_str()
                                )),
                                p,
                                loc.tr("一键导入", "Import"),
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Download),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.import_unmanaged_assets(Some(agent), cx);
                                }),
                            )
                            .into_any_element()
                        } else {
                            button(
                                SharedString::from(format!("agent-sync-drift-{}", agent.as_str())),
                                p,
                                loc.tr("同步修复", "Sync"),
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Refresh),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.open_sync_preview_modal(false, cx);
                                }),
                            )
                            .into_any_element()
                        }),
                )
            });

        surface_card_stretch(p, 14.0, p.border, body)
    }
}
