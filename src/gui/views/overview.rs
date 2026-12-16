//! View 1: Overview (`总览`) — Amethyst-glow Hero with flat inline KPI strip and 2-column Host Agent cards.

use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, button, hero_card_with_glow, inline_kpi_strip, status_dot,
        surface_card_stretch,
    },
    icons::svg_icon,
    ui_length,
};

use crate::{
    core::{apply::AgentScanSummary, model::AgentId},
    gui::{
        state::{ActiveModal, PrimaryView, UiLocale},
        views::PreenAppView,
    },
};

impl PreenAppView {
    pub(super) fn render_overview_view(
        &self,
        p: &ThemePalette,
        glow_time: Option<f32>,
        pulse: Option<f32>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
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
        let total_unmanaged = self.runtime.scan_report.total_unmanaged;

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
                total_unmanaged.to_string().into(),
                loc.tr("外部未纳管", "Unmanaged").into(),
            ),
        ];

        let (eyebrow_dot, eyebrow_text) = if total_unmanaged > 0 {
            (
                p.warning,
                match loc {
                    UiLocale::ZhCn => {
                        format!("检测到 {total_unmanaged} 项外部未纳管配置，可按需一键收编")
                    }
                    UiLocale::EnUs => {
                        format!("{total_unmanaged} external unmanaged items detected — adopt anytime")
                    }
                },
            )
        } else {
            (
                p.success_bright,
                loc.tr(
                    "所有已纳管 Skills 与 MCP 均处于原位直连就绪态",
                    "All managed Skills and MCP servers are linked in-place and ready",
                )
                .to_string(),
            )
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
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(ui_length(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(ui_length(260.0))
                            .flex()
                            .flex_col()
                            .gap(ui_length(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(7.0))
                                    .child(status_dot(eyebrow_dot, pulse, pulse.is_some()))
                                    .child(
                                        div()
                                            .text_size(ui_length(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.muted.to_hsla())
                                            .child(eyebrow_text),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(20.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(p.text.to_hsla())
                                    .child(loc.tr(
                                        "本地 Skills 与 MCP 服务集中管理",
                                        "Unified Local Skills & MCP Hub",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(12.5))
                                    .text_color(p.muted.to_hsla())
                                    .child(loc.tr(
                                        "一处维护资产，针对各客户端拨动开关即刻生效，零后台流量代理。",
                                        "Maintain once, toggle per client in-place with zero runtime traffic proxy.",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .when(total_unmanaged > 0, |row| {
                                row.child(button(
                                    "hero-import-all-unmanaged",
                                    p,
                                    loc.tr("一键收编未纳管", "Adopt Unmanaged"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Small,
                                    Some(IconName::Download),
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        this.import_unmanaged_assets(None, cx);
                                    }),
                                ))
                            })
                            .child(button(
                                "hero-rescan-agents",
                                p,
                                loc.tr("重新扫描", "Rescan"),
                                if total_unmanaged > 0 {
                                    ButtonVariant::Outline
                                } else {
                                    ButtonVariant::Primary
                                },
                                ButtonSize::Small,
                                Some(IconName::Refresh),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.refresh_host_scan(true, cx);
                                }),
                            )),
                    ),
            )
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle.alpha(0.75)))
            .child(inline_kpi_strip(p, &metrics));

        // 2-column Host Agent cards
        let summaries = self.runtime.scan_report.agents.clone();
        let mut agent_grid = div().w_full().flex().flex_col().gap(ui_length(14.0));
        for pair in summaries.chunks(2) {
            let mut row = div().w_full().flex().gap(ui_length(14.0));
            for summary in pair {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(self.render_host_agent_card(p, summary, cx)),
                );
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1().min_w_0());
            }
            agent_grid = agent_grid.child(row);
        }

        div()
            .w_full()
            .max_w(ui_length(1040.0))
            .mx_auto()
            .p(ui_length(24.0))
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            .child(hero_card_with_glow(p, glow_time, true, 15.0, hero_inner))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(ui_length(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text.to_hsla())
                            .child(loc.tr("本机客户端状态", "Local AI Clients")),
                    )
                    .child(
                        div()
                            .text_size(ui_length(12.0))
                            .text_color(p.subtle_text.to_hsla())
                            .child(loc.tr(
                                "点击「配置启停」可针对单个客户端批量开关全部资产",
                                "Click Configure to batch-toggle all assets for a single client",
                            )),
                    ),
            )
            .child(agent_grid)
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
        let dot_color = if summary.detected {
            p.success_bright
        } else {
            p.subtle_text
        };
        let status_text = if summary.detected {
            loc.tr("已就绪", "Ready")
        } else {
            loc.tr("未检出", "Not Found")
        };

        let active_skills: Vec<String> = self
            .config
            .skills
            .iter()
            .filter(|(_, e)| e.agents.contains(&agent))
            .map(|(id, _)| id.clone())
            .collect();
        let active_mcps: Vec<String> = self
            .config
            .mcp_servers
            .iter()
            .filter(|(_, e)| e.agents.contains(&agent))
            .map(|(id, _)| id.clone())
            .collect();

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
                    .id(SharedString::from(format!("agent-skill-jump-{agent}-{sid}")))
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

        let count_line = match loc {
            UiLocale::ZhCn => format!(
                "已启用 {} 项 Skills · {} 项 MCP 服务",
                active_skills.len(),
                active_mcps.len()
            ),
            UiLocale::EnUs => format!(
                "{} Skills · {} MCP servers active",
                active_skills.len(),
                active_mcps.len()
            ),
        };

        let body = div()
            .w_full()
            .p(ui_length(18.0))
            .flex()
            .flex_col()
            .justify_between()
            .gap(ui_length(14.0))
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
                                    .text_size(ui_length(12.0))
                                    .text_color(p.muted.to_hsla())
                                    .child(count_line),
                            ),
                    )
                    .child(button(
                        SharedString::from(format!("agent-batch-open-{}", agent.as_str())),
                        p,
                        loc.tr("配置启停", "Configure"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Sliders),
                        false,
                        false,
                        None,
                        cx.listener(move |this, _, _, cx| {
                            this.active_modal = Some(ActiveModal::AgentBatch(agent));
                            cx.notify();
                        }),
                    )),
            )
            .child(if pill_items.is_empty() {
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.subtle_text.to_hsla())
                    .child(loc.tr("暂未在此客户端启用托管资产", "No managed assets enabled yet"))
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
            .when(unmanaged_count > 0, |col| {
                let unmanaged_msg = match loc {
                    UiLocale::ZhCn => format!("发现 {unmanaged_count} 项外部未纳管条目"),
                    UiLocale::EnUs => format!("{unmanaged_count} external unmanaged items"),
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
                                        .child(unmanaged_msg),
                                ),
                        )
                        .child(button(
                            SharedString::from(format!("agent-import-unmanaged-{}", agent.as_str())),
                            p,
                            loc.tr("收编", "Adopt"),
                            ButtonVariant::Ghost,
                            ButtonSize::Small,
                            Some(IconName::Download),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.import_unmanaged_assets(Some(agent), cx);
                            }),
                        )),
                )
            });

        surface_card_stretch(p, 14.0, p.border, body)
    }
}
