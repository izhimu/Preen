//! View 3: MCP Servers Studio — 100% bilingual left `286px` searchable 2-line list with live
//! probe/drift status dots, `Probe All` + total Token budget summary, and right detail workbench
//! with 1-click Apply to All Detected / Disable All, Detected-first collapsible 16-client matrix,
//! masked env/header inspector, and collapsible per-tool handshake diagnostics.

use std::collections::BTreeSet;

use gpui::{AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*, px};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, button, button_with_spinner, empty_state, ergonomic_switch_tile,
        segmented_pill_group, status_dot, surface_card,
    },
    motion::{DURATION_FAST, animated_collapse, with_focus_visible},
    ui_length,
};

use crate::{
    core::model::{AgentId, McpServerEntry, McpTransport},
    gui::{
        state::{ActiveModal, McpListFilter, ToastTone, UiLocale},
        theme::mcp_protocol_color,
        views::{PreenAppView, centered_segmented_pill_item, ellipsize_single_line},
    },
    secret::mask_display_value,
};

impl PreenAppView {
    pub(super) fn filtered_mcp_servers(&self, cx: &Context<Self>) -> Vec<(String, McpServerEntry)> {
        let query = self
            .mcp_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        let filter = self.runtime.mcp_filter;

        self.config
            .mcp_servers
            .iter()
            .filter(|(_, entry)| filter.matches(entry.transport))
            .filter(|(id, entry)| {
                if query.is_empty() {
                    return true;
                }
                id.to_ascii_lowercase().contains(&query)
                    || entry
                        .endpoint_summary()
                        .to_ascii_lowercase()
                        .contains(&query)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub(super) fn render_mcp_view(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let filter = self.runtime.mcp_filter;
        let filtered = self.filtered_mcp_servers(cx);

        let active_id = self
            .runtime
            .selected_mcp
            .as_ref()
            .filter(|sel| filtered.iter().any(|(id, _)| id == *sel))
            .cloned()
            .or_else(|| filtered.first().map(|(id, _)| id.clone()));

        let selected_pair = active_id
            .as_ref()
            .and_then(|id| filtered.iter().find(|(k, _)| k == id));

        let detected_mcp_agents: BTreeSet<AgentId> = self
            .detected_agent_set()
            .into_iter()
            .filter(|a| a.supports_mcp())
            .collect();
        let total_mcp_capable_cnt = AgentId::ALL
            .into_iter()
            .filter(|a| a.supports_mcp())
            .count()
            .max(1);

        let filter_pills: Vec<AnyElement> = McpListFilter::ALL
            .into_iter()
            .map(|f| {
                centered_segmented_pill_item(
                    p,
                    ("mcp-filter-pill", f.index()),
                    f.label_localized(loc),
                    filter == f,
                    6.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.mcp_filter = f;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let list_rows: Vec<AnyElement> = filtered
            .iter()
            .map(|(id, entry)| {
                let is_sel = active_id.as_deref() == Some(id.as_str());
                self.render_mcp_list_row(
                    p,
                    id,
                    entry,
                    is_sel,
                    &detected_mcp_agents,
                    total_mcp_capable_cnt,
                    cx,
                )
            })
            .collect();

        let probing_all = self.runtime.probing_all_mcps.as_ref();
        let probe_all_label = match probing_all {
            Some(prog) => match loc {
                UiLocale::ZhCn => format!("自检 {}/{}…", prog.completed, prog.total),
                UiLocale::EnUs => format!("Probing {}/{}…", prog.completed, prog.total),
            },
            None => loc.tr("全部自检", "Probe All").to_string(),
        };

        let total_probed_tokens: usize = self
            .config
            .mcp_servers
            .iter()
            .filter(|(_, e)| !e.agents.is_empty())
            .filter_map(|(id, _)| self.runtime.probe_reports.get(id))
            .filter(|r| r.ok)
            .map(|r| r.estimated_tokens)
            .sum();

        let left_rail = div()
            .w(ui_length(layout.rail_width()))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(p.border_subtle.to_hsla())
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .p(ui_length(14.0))
                    .flex()
                    .flex_col()
                    .gap(ui_length(10.0))
                    .border_b_1()
                    .border_color(p.border_subtle.to_hsla())
                    .child(self.mcp_search_input.clone())
                    .child(segmented_pill_group(
                        p,
                        "mcp-filter-group",
                        filter.index(),
                        true,
                        filter_pills,
                    )),
            )
            .child(
                div()
                    .id("mcp-left-list-scroll")
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .p(ui_length(10.0))
                    .flex()
                    .flex_col()
                    .gap(ui_length(4.0))
                    .child(if list_rows.is_empty() {
                        div()
                            .py(ui_length(36.0))
                            .px(ui_length(12.0))
                            .text_size(ui_length(12.0))
                            .text_color(p.subtle_text.to_hsla())
                            .child(if self.config.mcp_servers.is_empty() {
                                loc.tr(
                                    "暂无已纳管的 MCP 服务，点击右上角「新增 MCP」或粘贴 JSON 导入。",
                                    "No managed MCP servers yet. Click Add MCP or paste a JSON snippet.",
                                )
                            } else {
                                loc.tr("没有匹配筛选条件的 MCP 服务。", "No MCP servers match the current filter.")
                            })
                            .into_any_element()
                    } else {
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(ui_length(4.0))
                            .children(list_rows)
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .w_full()
                    .p(ui_length(10.0))
                    .border_t_1()
                    .border_color(p.border_subtle.to_hsla())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(8.0))
                    .child(button_with_spinner(
                        "mcp-rail-probe-all",
                        p,
                        probe_all_label,
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Pulse),
                        probing_all.is_some(),
                        false,
                        probing_all.is_some() || self.config.mcp_servers.is_empty(),
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.trigger_probe_all_mcps(cx);
                        }),
                    ))
                    .when(total_probed_tokens > 0, |bar| {
                        bar.child(
                            div()
                                .px(ui_length(7.0))
                                .py(ui_length(2.0))
                                .rounded(ui_length(5.0))
                                .bg(p.secondary)
                                .font_family("monospace")
                                .text_size(ui_length(10.6))
                                .text_color(p.muted.to_hsla())
                                .child(format!("~{total_probed_tokens} tok")),
                        )
                    }),
            );

        let right_detail = div()
            .id("mcp-right-detail-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py(ui_length(24.0))
            .px(ui_length(layout.detail_padding()))
            .child(match selected_pair {
                Some((id, entry)) => self
                    .render_mcp_detail_pane(layout, p, id, entry, cx)
                    .into_any_element(),
                None => div()
                    .w_full()
                    .h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(ui_length(16.0))
                    .child(empty_state(
                        p,
                        IconName::Cpu,
                        loc.tr("集中管理本地与远程 MCP 服务", "Manage Local & Remote MCP Servers"),
                        loc.tr(
                            "统一维护 Stdio / Streamable HTTP / SSE 服务配置，支持粘贴 JSON 批量导入与工具 Token 探测。",
                            "Maintain Stdio, Streamable HTTP, and SSE MCP configs once, paste JSON snippets, and probe tool tokens.",
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(button(
                                "mcp-empty-add",
                                p,
                                loc.tr("新增 MCP 服务", "Add MCP Server"),
                                ButtonVariant::Primary,
                                ButtonSize::Small,
                                Some(IconName::Plus),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.open_mcp_editor(None, false, cx);
                                }),
                            ))
                            .child(button(
                                "mcp-empty-paste-json",
                                p,
                                loc.tr("粘贴 JSON 导入", "Paste JSON"),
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
                    )
                    .into_any_element(),
            });

        div()
            .w_full()
            .h_full()
            .overflow_hidden()
            .flex()
            .child(left_rail)
            .child(right_detail)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_mcp_list_row(
        &self,
        p: &ThemePalette,
        server_id: &str,
        entry: &McpServerEntry,
        selected: bool,
        detected_mcp_agents: &BTreeSet<AgentId>,
        total_mcp_capable_cnt: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sid = server_id.to_owned();
        let row_title = server_id.to_owned();
        let (enabled_cnt, denom_cnt) = if !detected_mcp_agents.is_empty() {
            (
                entry.agents.intersection(detected_mcp_agents).count(),
                detected_mcp_agents.len(),
            )
        } else {
            (entry.agents.len(), total_mcp_capable_cnt)
        };
        let proto_color = mcp_protocol_color(p);
        let proto_label = entry.transport.as_str();
        let summary = ellipsize_single_line(&entry.endpoint_summary(), 30);

        let has_drift = self
            .runtime
            .scan_report
            .agents
            .iter()
            .any(|a| a.drifted_mcps.iter().any(|d| d.server_id == server_id));
        let health_dot = match self.runtime.probe_reports.get(server_id) {
            Some(rep) if rep.ok => Some(p.success_bright),
            Some(_) => Some(p.danger),
            None if has_drift => Some(p.warning),
            None => None,
        };

        let sel_bg = p.selection;
        let hover_bg = p.hover;
        let accent = p.accent;
        let border_sel = p.accent.alpha(0.45);
        let text_c = p.text;
        let muted_c = p.muted;
        let sec_bg = p.secondary;
        let sec_fg = if enabled_cnt > 0 {
            p.secondary_foreground
        } else {
            p.subtle_text
        };

        let on_select = cx.listener(move |this, _, _, cx| {
            this.runtime.selected_mcp = Some(sid.clone());
            this.runtime.mcp_expand_tools = false;
            cx.notify();
        });

        with_focus_visible(move |show_focus| {
            div()
                .id(SharedString::from(format!("mcp-row-{row_title}")))
                .tab_index(0)
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .px(ui_length(12.0))
                .py(ui_length(9.5))
                .rounded(ui_length(9.0))
                .border_1()
                .border_color(if selected {
                    border_sel.to_hsla()
                } else {
                    perch_ui::Color::TRANSPARENT.to_hsla()
                })
                .bg(if selected {
                    sel_bg
                } else {
                    perch_ui::Color::TRANSPARENT
                })
                .when(show_focus, |el| {
                    el.focus(move |s| s.border_color(accent.to_hsla()))
                })
                .cursor_pointer()
                .hover(move |s| if selected { s } else { s.bg(hover_bg) })
                .on_click(on_select)
                .flex()
                .flex_col()
                .gap(ui_length(4.0))
                .child(
                    div()
                        .w_full()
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
                                .gap(ui_length(6.0))
                                .when_some(health_dot, |r, dc| r.child(status_dot(dc, None, false)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(ui_length(13.0))
                                        .font_weight(if selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(text_c.to_hsla())
                                        .line_clamp(1)
                                        .text_ellipsis()
                                        .child(row_title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .px(ui_length(6.5))
                                .py(ui_length(1.0))
                                .rounded(ui_length(5.0))
                                .bg(sec_bg)
                                .text_size(ui_length(10.8))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(sec_fg.to_hsla())
                                .child(format!("{enabled_cnt}/{denom_cnt}")),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(ui_length(6.0))
                        .child(
                            div()
                                .flex_none()
                                .text_size(ui_length(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(proto_color.to_hsla())
                                .child(proto_label),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui_length(11.5))
                                .text_color(muted_c.to_hsla())
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(summary),
                        ),
                )
                .into_any_element()
        })
        .into_any_element()
    }

    fn render_mcp_detail_pane(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        server_id: &str,
        entry: &McpServerEntry,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let proto_color = mcp_protocol_color(p);
        let is_probing = self.runtime.probing_mcp.as_deref() == Some(server_id);
        let probe_report = self.runtime.probe_reports.get(server_id);
        let reveal_secrets = self.runtime.reveal_mcp_secrets;

        let sid_probe = server_id.to_owned();
        let sid_edit = server_id.to_owned();
        let sid_del = server_id.to_owned();
        let sid_batch_all = server_id.to_owned();
        let sid_batch_off = server_id.to_owned();
        let endpoint_text = entry.endpoint_summary();
        let endpoint_copy = endpoint_text.clone();

        let detected_set = self.detected_agent_set();
        let detected_agents: Vec<AgentId> = AgentId::ALL
            .into_iter()
            .filter(|a| a.supports_mcp() && detected_set.contains(a))
            .collect();
        let undetected_agents: Vec<AgentId> = AgentId::ALL
            .into_iter()
            .filter(|a| a.supports_mcp() && !detected_set.contains(a))
            .collect();

        let compatible_detected: BTreeSet<AgentId> = detected_agents
            .iter()
            .copied()
            .filter(|a| entry.transport != McpTransport::Sse || a.supports_sse())
            .collect();

        let build_matrix = |agents: &[AgentId], cx: &mut Context<Self>| -> gpui::Div {
            let mut matrix = div().w_full().flex().flex_col().gap(ui_length(10.0));
            let cols = layout.matrix_columns();
            for pair in agents.chunks(cols) {
                let mut row = div().w_full().flex().gap(ui_length(10.0));
                for &agent in pair {
                    let is_on = entry.agents.contains(&agent);
                    let unsupported_sse =
                        entry.transport == McpTransport::Sse && !agent.supports_sse();
                    let drifted = self
                        .runtime
                        .scan_report
                        .agents
                        .iter()
                        .find(|a| a.agent == agent)
                        .is_some_and(|s| s.drifted_mcps.iter().any(|d| d.server_id == server_id));

                    let subtitle = if unsupported_sse {
                        loc.tr(
                            "不支持旧版 SSE 传输协议",
                            "Legacy SSE transport unsupported",
                        )
                    } else if drifted {
                        loc.tr(
                            "检测到外部修改 · 点击重新同步",
                            "Drifted externally · Click to sync",
                        )
                    } else if is_on {
                        loc.tr("已启用 · 原生配置已写入", "Enabled · Written in-place")
                    } else {
                        loc.tr("未启用 · 点击立即接入", "Disabled · Click to connect")
                    };
                    let sid = server_id.to_owned();
                    row = row.child(div().flex_1().min_w_0().child(ergonomic_switch_tile(
                        p,
                        SharedString::from(format!("mcp-agent-switch-{sid}-{agent}")),
                        is_on,
                        unsupported_sse,
                        agent.display_name(),
                        subtitle,
                        Some(agent.subtitle().into()),
                        cx.listener(move |this, _, _, cx| {
                            this.toggle_mcp_on_agent(&sid, agent, !is_on, cx);
                        }),
                    )));
                }
                for _ in 0..crate::gui::shell::empty_slots(cols, pair.len()) {
                    row = row.child(div().flex_1().min_w_0());
                }
                matrix = matrix.child(row);
            }
            matrix
        };

        let detected_matrix = build_matrix(&detected_agents, cx);
        let undetected_matrix = build_matrix(&undetected_agents, cx);
        let show_other = self.runtime.show_undetected_agents;
        let other_cnt = undetected_agents.len();

        // Masked env / headers rows
        let mut kv_pairs: Vec<(String, String)> = Vec::new();
        for (k, v) in &entry.env {
            kv_pairs.push((k.clone(), mask_display_value(k, v, reveal_secrets)));
        }
        for (k, v) in &entry.headers {
            kv_pairs.push((k.clone(), mask_display_value(k, v, reveal_secrets)));
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            // Header
            .child(
                div()
                    .w_full()
                    .pb(ui_length(14.0))
                    .border_b_1()
                    .border_color(p.border_subtle.to_hsla())
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(ui_length(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(ui_length(220.0))
                            .flex()
                            .flex_col()
                            .gap(ui_length(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(18.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.text.to_hsla())
                                            .child(server_id.to_owned()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .px(ui_length(8.0))
                                            .py(ui_length(2.5))
                                            .rounded(ui_length(5.5))
                                            .bg(proto_color.alpha(0.13))
                                            .text_size(ui_length(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(proto_color.to_hsla())
                                            .child(entry.transport.display_label()),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(ui_length(12.0))
                                    .text_color(p.muted.to_hsla())
                                    .truncate()
                                    .child(endpoint_text.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(button_with_spinner(
                                "mcp-detail-probe-btn",
                                p,
                                if is_probing {
                                    loc.tr("探测中…", "Probing…")
                                } else {
                                    loc.tr("握手自检", "Probe")
                                },
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Pulse),
                                is_probing,
                                false,
                                is_probing,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.trigger_mcp_probe(sid_probe.clone(), cx);
                                }),
                            ))
                            .child(button(
                                "mcp-detail-edit-btn",
                                p,
                                loc.tr("编辑", "Edit"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Edit),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.open_mcp_editor(Some(sid_edit.clone()), false, cx);
                                }),
                            ))
                            .child(button(
                                "mcp-detail-del-btn",
                                p,
                                loc.tr("移除", "Remove"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Trash),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.active_modal = Some(ActiveModal::ConfirmDeleteMcp {
                                        server_id: sid_del.clone(),
                                    });
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            // L1 Core Focus: Instant Per-Agent Switches + Batch Bar
            .child(surface_card(
                p,
                14.0,
                p.border,
                div()
                    .w_full()
                    .p(ui_length(18.0))
                    .flex()
                    .flex_col()
                    .gap(ui_length(12.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(10.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(2.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text.to_hsla())
                                            .child(loc.tr("客户端启用状态", "Client Enablement")),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.3))
                                            .text_color(p.subtle_text.to_hsla())
                                            .child(loc.tr(
                                                "切换即刻无损原位写入，完整保留手写参数与注释",
                                                "Toggles apply in-place immediately while preserving handwritten keys & comments",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(6.0))
                                    .child(button(
                                        "mcp-batch-enable-detected",
                                        p,
                                        loc.tr("全部已检出启用", "Enable All Detected"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Check),
                                        false,
                                        compatible_detected.is_empty(),
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.batch_set_mcp_agents(
                                                &sid_batch_all,
                                                compatible_detected.clone(),
                                                cx,
                                            );
                                        }),
                                    ))
                                    .child(button(
                                        "mcp-batch-disable-all",
                                        p,
                                        loc.tr("全部停用", "Disable All"),
                                        ButtonVariant::Ghost,
                                        ButtonSize::Small,
                                        None,
                                        false,
                                        entry.agents.is_empty(),
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.batch_set_mcp_agents(
                                                &sid_batch_off,
                                                BTreeSet::new(),
                                                cx,
                                            );
                                        }),
                                    )),
                            ),
                    )
                    .when(!detected_agents.is_empty(), |col| col.child(detected_matrix))
                    .when(other_cnt > 0, |col| {
                        let lbl = match (loc, show_other) {
                            (UiLocale::ZhCn, false) => format!("展开其余 {other_cnt} 个未检出客户端"),
                            (UiLocale::ZhCn, true) => format!("收起 {other_cnt} 个未检出客户端"),
                            (UiLocale::EnUs, false) => format!("Show {other_cnt} undetected clients"),
                            (UiLocale::EnUs, true) => format!("Hide {other_cnt} undetected clients"),
                        };
                        col.child(
                            div().w_full().flex().justify_start().child(button(
                                "mcp-toggle-undetected-matrix",
                                p,
                                lbl,
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(if show_other {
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
                            "mcp-undetected-matrix-collapse",
                            show_other,
                            DURATION_FAST,
                            undetected_matrix,
                        ))
                    }),
            ))
            // L3 Technical Recess: Endpoint, Masked Env/Headers & Live Handshake Diagnostics
            .child(
                div()
                    .w_full()
                    .rounded(ui_length(12.0))
                    .border_1()
                    .border_color(p.border_subtle.to_hsla())
                    .bg(p.console_bg)
                    .p(ui_length(16.0))
                    .flex()
                    .flex_col()
                    .gap(ui_length(12.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(10.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .font_family("monospace")
                                    .text_size(ui_length(12.0))
                                    .text_color(p.text.to_hsla())
                                    .truncate()
                                    .child(endpoint_text),
                            )
                            .child(button(
                                "mcp-copy-endpoint-btn",
                                p,
                                loc.tr("复制", "Copy"),
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Copy),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        endpoint_copy.clone(),
                                    ));
                                    let msg = this.ui_prefs.locale.tr(
                                        "已复制 MCP 启动命令或端点",
                                        "Copied MCP command or endpoint",
                                    );
                                    this.show_toast_toned(msg, ToastTone::Info, cx);
                                }),
                            )),
                    )
                    .when(!kv_pairs.is_empty(), |col| {
                        let rows: Vec<AnyElement> = kv_pairs
                            .into_iter()
                            .map(|(k, v)| {
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(ui_length(12.0))
                                    .child(
                                        div()
                                            .font_family("monospace")
                                            .text_size(ui_length(11.5))
                                            .text_color(p.muted.to_hsla())
                                            .child(k),
                                    )
                                    .child(
                                        div()
                                            .font_family("monospace")
                                            .text_size(ui_length(11.5))
                                            .text_color(p.text.to_hsla())
                                            .truncate()
                                            .child(v),
                                    )
                                    .into_any_element()
                            })
                            .collect();
                        col.child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.muted.to_hsla())
                                            .child(loc.tr("环境变量与请求头", "Environment & Headers")),
                                    )
                                    .child(button(
                                        "mcp-toggle-reveal-secrets",
                                        p,
                                        if reveal_secrets {
                                            loc.tr("隐藏密钥", "Mask Secrets")
                                        } else {
                                            loc.tr("显示明文", "Reveal")
                                        },
                                        ButtonVariant::Ghost,
                                        ButtonSize::Small,
                                        Some(if reveal_secrets {
                                            IconName::EyeOff
                                        } else {
                                            IconName::Eye
                                        }),
                                        false,
                                        false,
                                        None,
                                        cx.listener(|this, _, _, cx| {
                                            this.runtime.reveal_mcp_secrets =
                                                !this.runtime.reveal_mcp_secrets;
                                            cx.notify();
                                        }),
                                    )),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(5.0))
                                    .children(rows),
                            )
                    })
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(match probe_report {
                        None => div()
                            .text_size(ui_length(11.8))
                            .text_color(p.subtle_text.to_hsla())
                            .child(loc.tr(
                                "按需点击右上角「握手自检」探测工具清单与常驻上下文 Token 估算。",
                                "Click Probe above to verify handshake health, tools, and context token overhead.",
                            ))
                            .into_any_element(),
                        Some(rep) if rep.ok => {
                            let token_color = if rep.estimated_tokens > 6000 {
                                p.danger
                            } else if rep.estimated_tokens > 2000 {
                                p.warning
                            } else {
                                p.success_bright
                            };
                            let summary_line = match loc {
                                UiLocale::ZhCn => format!(
                                    "握手成功 · {} ms · {} 个工具",
                                    rep.latency_ms,
                                    rep.tools.len()
                                ),
                                UiLocale::EnUs => format!(
                                    "Handshake healthy · {} ms · {} tools",
                                    rep.latency_ms,
                                    rep.tools.len()
                                ),
                            };
                            let tok_label = match loc {
                                UiLocale::ZhCn => format!("常驻约 ~{} Tokens", rep.estimated_tokens),
                                UiLocale::EnUs => format!("~{} context tokens", rep.estimated_tokens),
                            };
                            let expand_tools = self.runtime.mcp_expand_tools;

                            let tool_rows: Vec<AnyElement> = rep
                                .tools
                                .iter()
                                .map(|tool| {
                                    div()
                                        .w_full()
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
                                                .gap(ui_length(8.0))
                                                .child(
                                                    div()
                                                        .font_family("monospace")
                                                        .text_size(ui_length(11.3))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(p.text.to_hsla())
                                                        .child(tool.name.clone()),
                                                )
                                                .when(!tool.description.is_empty(), |r| {
                                                    r.child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_size(ui_length(11.0))
                                                            .text_color(p.subtle_text.to_hsla())
                                                            .truncate()
                                                            .child(tool.description.clone()),
                                                    )
                                                }),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .font_family("monospace")
                                                .text_size(ui_length(10.6))
                                                .text_color(p.muted.to_hsla())
                                                .child(format!("~{} tok", tool.estimated_tokens)),
                                        )
                                        .into_any_element()
                                })
                                .collect();

                            let compact_names = if rep.tools.is_empty() {
                                loc.tr("未暴露任何工具", "No tools exposed").to_string()
                            } else {
                                rep.tools
                                    .iter()
                                    .take(12)
                                    .map(|t| t.name.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" · ")
                            };

                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(ui_length(8.0))
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap(ui_length(10.0))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(ui_length(6.0))
                                                .child(status_dot(p.success_bright, None, false))
                                                .child(
                                                    div()
                                                        .text_size(ui_length(12.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(p.text.to_hsla())
                                                        .child(summary_line),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .px(ui_length(8.0))
                                                .py(ui_length(2.5))
                                                .rounded(ui_length(5.5))
                                                .bg(token_color.alpha(0.14))
                                                .font_family("monospace")
                                                .text_size(ui_length(11.2))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(token_color.to_hsla())
                                                .child(tok_label),
                                        ),
                                )
                                .when(!expand_tools, |col| {
                                    col.child(
                                        div()
                                            .font_family("monospace")
                                            .text_size(ui_length(11.5))
                                            .line_height(ui_length(18.0))
                                            .text_color(p.muted.to_hsla())
                                            .child(compact_names),
                                    )
                                })
                                .when(!rep.tools.is_empty(), |col| {
                                    col.child(
                                        div().w_full().flex().justify_start().child(button(
                                            "mcp-toggle-tool-details",
                                            p,
                                            if expand_tools {
                                                loc.tr("收起工具明细", "Hide tool details")
                                            } else {
                                                loc.tr("展开每个工具 Token 明细", "Inspect per-tool tokens")
                                            },
                                            ButtonVariant::Ghost,
                                            ButtonSize::Small,
                                            Some(if expand_tools {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            }),
                                            false,
                                            false,
                                            None,
                                            cx.listener(|this, _, _, cx| {
                                                this.runtime.mcp_expand_tools =
                                                    !this.runtime.mcp_expand_tools;
                                                cx.notify();
                                            }),
                                        )),
                                    )
                                    .child(animated_collapse(
                                        "mcp-tool-details-collapse",
                                        expand_tools,
                                        DURATION_FAST,
                                        div()
                                            .w_full()
                                            .flex()
                                            .flex_col()
                                            .gap(ui_length(5.0))
                                            .children(tool_rows),
                                    ))
                                })
                                .into_any_element()
                        }
                        Some(rep) => div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(ui_length(6.0))
                            .child(status_dot(p.danger, None, false))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(ui_length(12.0))
                                    .text_color(p.danger.to_hsla())
                                    .child(match loc {
                                        UiLocale::ZhCn => format!(
                                            "握手失败（{} ms）：{}",
                                            rep.latency_ms,
                                            rep.error.as_deref().unwrap_or("连接异常")
                                        ),
                                        UiLocale::EnUs => format!(
                                            "Handshake failed ({} ms): {}",
                                            rep.latency_ms,
                                            rep.error.as_deref().unwrap_or("Connection failed")
                                        ),
                                    }),
                            )
                            .into_any_element(),
                    }),
            )
    }
}
