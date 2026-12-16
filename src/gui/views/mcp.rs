//! View 3: MCP Servers Studio — Left `282px` searchable 2-line list + Right detail workbench with
//! 2x2 Fitts's-law per-Agent switches, masked environment/header inspector, and on-demand handshake
//! & Schema Token overhead probing.

use gpui::{AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*, px};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, button, button_with_spinner, empty_state, ergonomic_switch_tile,
        segmented_pill_group, segmented_pill_item_sized, status_dot, surface_card,
    },
    motion::with_focus_visible,
    ui_length,
};

use crate::{
    core::model::{AgentId, McpServerEntry},
    gui::{
        state::{ActiveModal, McpListFilter},
        theme::mcp_protocol_color,
        views::PreenAppView,
    },
    secret::mask_display_value,
};

impl PreenAppView {
    pub(super) fn render_mcp_view(&self, p: &ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let query = self
            .mcp_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        let filter = self.runtime.mcp_filter;

        let filtered: Vec<(String, McpServerEntry)> = self
            .config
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
            .collect();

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

        let loc = self.ui_prefs.locale;
        let filter_pills: Vec<AnyElement> = McpListFilter::ALL
            .into_iter()
            .map(|f| {
                segmented_pill_item_sized(
                    p,
                    ("mcp-filter-pill", f.index()),
                    f.label_localized(loc),
                    None,
                    filter == f,
                    None,
                    true,
                    8.0,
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
                self.render_mcp_list_row(p, id, entry, is_sel, cx)
            })
            .collect();

        let left_rail = div()
            .w(ui_length(282.0))
            .flex_none()
            .h_full()
            .bg(p.background)
            .border_r_1()
            .border_color(p.border_subtle.to_hsla())
            .flex()
            .flex_col()
            .child(
                div()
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
                    .flex_1()
                    .min_h_0()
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
                                "暂无已纳管的 MCP 服务，点击右上角「新增 MCP」或运行存量扫描。"
                            } else {
                                "没有匹配筛选条件的 MCP 服务。"
                            })
                            .into_any_element()
                    } else {
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(ui_length(4.0))
                            .children(list_rows)
                            .into_any_element()
                    }),
            );

        let right_detail = div()
            .id("mcp-right-detail-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .bg(p.background)
            .p(ui_length(24.0))
            .child(match selected_pair {
                Some((id, entry)) => self
                    .render_mcp_detail_pane(p, id, entry, cx)
                    .into_any_element(),
                None => div()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(empty_state(
                        p,
                        IconName::Cpu,
                        "集中管理本地与远程 MCP 服务",
                        "统一维护 Stdio / Streamable HTTP / SSE 服务配置，按客户端无损开关并按需探测工具 Token 开销。",
                    ))
                    .into_any_element(),
            });

        div().w_full().h_full().flex().child(left_rail).child(right_detail)
    }

    fn render_mcp_list_row(
        &self,
        p: &ThemePalette,
        server_id: &str,
        entry: &McpServerEntry,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sid = server_id.to_owned();
        let row_title = server_id.to_owned();
        let enabled_cnt = entry.agents.len();
        let proto_color = mcp_protocol_color(p);
        let proto_label = entry.transport.as_str();
        let summary = entry.endpoint_summary();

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
            cx.notify();
        });

        with_focus_visible(move |show_focus| {
            div()
                .id(SharedString::from(format!("mcp-row-{row_title}")))
                .tab_index(0)
                .w_full()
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
                                .text_size(ui_length(13.0))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(text_c.to_hsla())
                                .truncate()
                                .child(row_title.clone()),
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
                                .child(format!("{enabled_cnt}/{}", AgentId::ALL.len())),
                        ),
                )
                .child(
                    div()
                        .w_full()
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
                                .truncate()
                                .child(summary),
                        ),
                )
                .into_any_element()
        })
        .into_any_element()
    }

    fn render_mcp_detail_pane(
        &self,
        p: &ThemePalette,
        server_id: &str,
        entry: &McpServerEntry,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let proto_color = mcp_protocol_color(p);
        let is_probing = self.runtime.probing_mcp.as_deref() == Some(server_id);
        let probe_report = self.runtime.probe_reports.get(server_id);
        let reveal_secrets = self.runtime.reveal_mcp_secrets;

        let sid_probe = server_id.to_owned();
        let sid_edit = server_id.to_owned();
        let sid_del = server_id.to_owned();
        let endpoint_text = entry.endpoint_summary();
        let endpoint_copy = endpoint_text.clone();

        let loc = self.ui_prefs.locale;
        // L1 Primary Focus: 2-column whole-card ergonomic Agent switches
        let mut agent_matrix = div().w_full().flex().flex_col().gap(ui_length(10.0));
        for pair in AgentId::ALL.chunks(2) {
            let mut row = div().w_full().flex().gap(ui_length(10.0));
            for &agent in pair {
                let is_on = entry.agents.contains(&agent);
                let subtitle = if is_on {
                    loc.tr("已启用 · 原生配置已写入", "Enabled · Written in-place")
                } else {
                    loc.tr("未启用 · 点击立即接入", "Disabled · Click to connect")
                };
                let sid = server_id.to_owned();
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(ergonomic_switch_tile(
                            p,
                            SharedString::from(format!("mcp-agent-switch-{sid}-{agent}")),
                            is_on,
                            false,
                            agent.display_name(),
                            subtitle,
                            Some(agent.subtitle().into()),
                            cx.listener(move |this, _, _, cx| {
                                this.toggle_mcp_on_agent(&sid, agent, !is_on, cx);
                            }),
                        )),
                );
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1().min_w_0());
            }
            agent_matrix = agent_matrix.child(row);
        }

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
            .max_w(ui_length(860.0))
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
                                    this.open_mcp_editor(Some(sid_edit.clone()), cx);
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
            // L1 Core Focus: Instant Per-Agent Switches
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
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(ui_length(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text.to_hsla())
                                    .child("客户端启用状态"),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(11.5))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child("切换即刻原位更新目标配置并保留手写项"),
                            ),
                    )
                    .child(agent_matrix),
            ))
            // L3 Technical Recess: Endpoint, Masked Env/Headers & On-Demand Handshake Diagnostics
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
                                "复制",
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
                                    this.show_toast("已复制 MCP 启动命令或端点", cx);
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
                                            .child("环境变量与请求头"),
                                    )
                                    .child(button(
                                        "mcp-toggle-reveal-secrets",
                                        p,
                                        if reveal_secrets { "隐藏密钥" } else { "显示明文" },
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
                            .child(
                                "按需点击右上角「握手自检」探测工具清单与常驻上下文 Token 估算。",
                            )
                            .into_any_element(),
                        Some(rep) if rep.ok => {
                            let token_color = if rep.estimated_tokens > 4000 {
                                p.warning
                            } else {
                                p.success_bright
                            };
                            let tool_names = if rep.tools.is_empty() {
                                "未暴露任何工具".to_string()
                            } else {
                                rep.tools
                                    .iter()
                                    .take(16)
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
                                                        .child(format!(
                                                            "握手成功 · {} ms · {} 个工具",
                                                            rep.latency_ms,
                                                            rep.tools.len()
                                                        )),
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
                                                .child(format!(
                                                    "常驻约 ~{} Tokens",
                                                    rep.estimated_tokens
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .font_family("monospace")
                                        .text_size(ui_length(11.5))
                                        .line_height(ui_length(18.0))
                                        .text_color(p.muted.to_hsla())
                                        .child(tool_names),
                                )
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
                                    .child(format!(
                                        "握手失败（{} ms）：{}",
                                        rep.latency_ms,
                                        rep.error.as_deref().unwrap_or("连接异常")
                                    )),
                            )
                            .into_any_element(),
                    }),
            )
    }
}
