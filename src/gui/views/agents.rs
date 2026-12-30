//! Master-Detail AI Agents Management View (`PrimaryView::Agents`):
//! - Left 285px rail: live search, `全部 / 已安装 / 残留数据` filter pills, total storage chip,
//!   version/residual badges, rescan spinner, and show/hide uninstalled catalog toggle.
//! - Right 3-card detail pane (`surface_card`, `14px` radius, `18px` padding, `max_w: 900px`):
//!   1. Overview & Lifecycle Header Card (Skills/MCP jump, Uninstall, multi-binary shadow warning,
//!      primary executable path + copy/open folder).
//!   2. User Directories & Storage Breakdown Card (disjoint categorized paths, byte sizes,
//!      copy & open directory actions).
//!   3. Two-Tier User Data Cleanup & Execution Output Card (`SafeSlim` cache/logs + optional
//!      session history vs `FullReset` with config snapshot & symlink guard, plus command output).

use gpui::{
    AnyElement, App, ClipboardItem, Context, Corners, FontWeight, Pixels, SharedString, Window,
    div, prelude::*,
};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, alert_dialog_overlay, button, button_with_spinner, empty_state,
        ergonomic_switch_tile, modal_overlay, segmented_pill_group, status_dot, surface_card,
    },
    icons::svg_icon,
    motion::with_focus_visible,
    ui_length,
};

use crate::{
    core::{
        agent_lifecycle::{
            AgentActionOutcome, AgentCleanMode, AgentUninstallOptions, plan_or_clean_agent_data,
            plan_or_uninstall_agent,
        },
        agent_manager::{
            AgentDataCategory, AgentInventoryItem, AgentInventorySnapshot, AgentPresence,
            ManagedAgentId, format_bytes, scan_agent_inventory,
        },
        apply::detach_agent_bindings,
    },
    gui::{
        state::{ActiveModal, AgentActionBusyKind, AgentInventoryFilter, ToastTone, UiLocale},
        views::{PreenAppView, centered_segmented_pill_item},
    },
};

impl PreenAppView {
    pub(super) fn filtered_agent_inventory(&self, cx: &App) -> Vec<AgentInventoryItem> {
        let loc = self.ui_prefs.locale;
        let query = self
            .agent_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        let filter = self.runtime.agent_inventory_filter;
        let show_uninstalled = self.runtime.agent_show_uninstalled;

        self.runtime
            .agent_inventory
            .items
            .iter()
            .filter(|item| {
                match filter {
                    AgentInventoryFilter::All => {
                        if !show_uninstalled && item.presence == AgentPresence::NotInstalled {
                            return false;
                        }
                    }
                    AgentInventoryFilter::Installed => {
                        if item.presence != AgentPresence::Installed {
                            return false;
                        }
                    }
                    AgentInventoryFilter::Residual => {
                        if item.presence != AgentPresence::ResidualDataOnly {
                            return false;
                        }
                    }
                }

                if query.is_empty() {
                    return true;
                }
                let id_match = item.id.as_str().contains(&query);
                let name_match = item.id.display_name().to_ascii_lowercase().contains(&query);
                let summary_match = item
                    .id
                    .summary_localized(loc)
                    .to_ascii_lowercase()
                    .contains(&query);
                let bin_match = item.binaries.iter().any(|b| {
                    b.command_name.to_ascii_lowercase().contains(&query)
                        || b.path
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .contains(&query)
                });
                id_match || name_match || summary_match || bin_match
            })
            .cloned()
            .collect()
    }

    pub(super) fn rescan_agent_inventory_async(
        &mut self,
        show_toast: bool,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.agents_scanning {
            return;
        }
        self.runtime.agents_scanning = true;
        cx.notify();

        let paths = self.paths.clone();
        cx.spawn(async move |view, cx| {
            let local_snap = cx
                .background_executor()
                .spawn(async move { scan_agent_inventory(&paths, true) })
                .await;

            let _ = view.update(cx, |this, cx| {
                this.runtime.agents_scanning = false;
                let installed = local_snap.installed_count;
                let residual = local_snap.residual_count;
                this.runtime.agent_inventory = local_snap;
                if this.runtime.selected_managed_agent.is_none() {
                    this.runtime.selected_managed_agent = this
                        .runtime
                        .agent_inventory
                        .items
                        .iter()
                        .find(|i| i.presence != AgentPresence::NotInstalled)
                        .map(|i| i.id)
                        .or_else(|| ManagedAgentId::ALL.first().copied());
                }
                if show_toast {
                    let msg = match this.ui_prefs.locale {
                        UiLocale::ZhCn => format!(
                            "Agent 扫描完成：{} 款已安装，{} 款残留目录",
                            installed, residual
                        ),
                        UiLocale::EnUs => format!(
                            "Agent scan complete: {} installed, {} residual",
                            installed, residual
                        ),
                    };
                    this.show_toast_toned(msg, ToastTone::Success, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn trigger_clean_agent_slim_ui(
        &mut self,
        agent: ManagedAgentId,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.busy_agent_action.is_some() {
            return;
        }
        let Some(item) = self.runtime.agent_inventory.get(agent).cloned() else {
            return;
        };
        let include_sessions = self.runtime.agent_clean_include_sessions;
        self.runtime.busy_agent_action = Some((agent, AgentActionBusyKind::Cleaning));
        cx.notify();

        let paths = self.paths.clone();
        cx.spawn(async move |view, cx| {
            let (outcome, fresh_snap) = cx
                .background_executor()
                .spawn(async move {
                    let out = plan_or_clean_agent_data(
                        &paths,
                        &item,
                        AgentCleanMode::SafeSlim { include_sessions },
                        false,
                    );
                    let snap = scan_agent_inventory(&paths, true);
                    (out, snap)
                })
                .await;

            let _ = view.update(cx, |this, cx| {
                this.runtime.busy_agent_action = None;
                this.runtime.agent_inventory = fresh_snap;
                let msg = match this.ui_prefs.locale {
                    UiLocale::ZhCn => outcome.summary_zh.clone(),
                    UiLocale::EnUs => outcome.summary_en.clone(),
                };
                let tone = if outcome.ok {
                    ToastTone::Success
                } else {
                    ToastTone::Warning
                };
                this.runtime.agent_action_outcomes.insert(agent, outcome);
                this.show_toast_toned(msg, tone, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn confirm_uninstall_agent_ui(
        &mut self,
        agent: ManagedAgentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.busy_agent_action.is_some() {
            return;
        }
        let Some(item) = self.runtime.agent_inventory.get(agent).cloned() else {
            self.close_modal(window, cx);
            return;
        };
        let purge = self.runtime.agent_uninstall_purge_data;
        self.close_modal(window, cx);
        self.runtime.busy_agent_action = Some((agent, AgentActionBusyKind::Uninstalling));
        cx.notify();

        let paths = self.paths.clone();
        cx.spawn(async move |view, cx| {
            let (outcome, fresh_snap) = cx
                .background_executor()
                .spawn(async move {
                    let out = plan_or_uninstall_agent(
                        &paths,
                        &item,
                        AgentUninstallOptions {
                            purge_user_data: purge,
                            dry_run: false,
                        },
                    );
                    let snap = scan_agent_inventory(&paths, true);
                    (out, snap)
                })
                .await;

            let _ = view.update(cx, |this, cx| {
                this.runtime.busy_agent_action = None;
                this.runtime.agent_inventory = fresh_snap;
                if outcome.ok
                    && let Some(adapter_id) = agent.linked_adapter()
                {
                    let _ = detach_agent_bindings(
                        &this.paths,
                        &mut this.config,
                        &mut this.ledger,
                        adapter_id,
                    );
                }
                let msg = match this.ui_prefs.locale {
                    UiLocale::ZhCn => outcome.summary_zh.clone(),
                    UiLocale::EnUs => outcome.summary_en.clone(),
                };
                let tone = if outcome.ok {
                    ToastTone::Success
                } else {
                    ToastTone::Error
                };
                this.runtime.agent_action_outcomes.insert(agent, outcome);
                this.refresh_host_scan_async(false, cx);
                this.show_toast_toned(msg, tone, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn confirm_reset_agent_data_ui(
        &mut self,
        agent: ManagedAgentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.busy_agent_action.is_some() {
            return;
        }
        let Some(item) = self.runtime.agent_inventory.get(agent).cloned() else {
            self.close_modal(window, cx);
            return;
        };
        self.close_modal(window, cx);
        self.runtime.busy_agent_action = Some((agent, AgentActionBusyKind::Cleaning));
        cx.notify();

        let paths = self.paths.clone();
        cx.spawn(async move |view, cx| {
            let (outcome, fresh_snap) = cx
                .background_executor()
                .spawn(async move {
                    let out = plan_or_clean_agent_data(
                        &paths,
                        &item,
                        AgentCleanMode::FullReset {
                            include_workspaces: false,
                        },
                        false,
                    );
                    let snap = scan_agent_inventory(&paths, true);
                    (out, snap)
                })
                .await;

            let _ = view.update(cx, |this, cx| {
                this.runtime.busy_agent_action = None;
                this.runtime.agent_inventory = fresh_snap;
                if outcome.ok
                    && let Some(adapter_id) = agent.linked_adapter()
                {
                    let _ = detach_agent_bindings(
                        &this.paths,
                        &mut this.config,
                        &mut this.ledger,
                        adapter_id,
                    );
                }
                let msg = match this.ui_prefs.locale {
                    UiLocale::ZhCn => outcome.summary_zh.clone(),
                    UiLocale::EnUs => outcome.summary_en.clone(),
                };
                let tone = if outcome.ok {
                    ToastTone::Success
                } else {
                    ToastTone::Warning
                };
                this.runtime.agent_action_outcomes.insert(agent, outcome);
                this.refresh_host_scan_async(false, cx);
                this.show_toast_toned(msg, tone, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn render_agents_view(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let filter = self.runtime.agent_inventory_filter;
        let filtered = self.filtered_agent_inventory(cx);

        let absent_total = self
            .runtime
            .agent_inventory
            .items
            .iter()
            .filter(|i| i.presence == AgentPresence::NotInstalled)
            .count();

        let active_id = self
            .runtime
            .selected_managed_agent
            .filter(|sel| filtered.iter().any(|i| i.id == *sel))
            .or_else(|| filtered.first().map(|i| i.id));

        let active_item = active_id.and_then(|id| filtered.iter().find(|i| i.id == id));

        let filter_pills: Vec<AnyElement> = AgentInventoryFilter::ALL
            .into_iter()
            .map(|f| {
                centered_segmented_pill_item(
                    p,
                    ("agent-inv-filter-pill", f.index()),
                    f.label_localized(loc),
                    filter == f,
                    6.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.agent_inventory_filter = f;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let filtered_bytes: u64 = filtered.iter().map(|i| i.total_data_bytes).sum();

        let list_rows: Vec<AnyElement> = filtered
            .iter()
            .map(|item| {
                let is_sel = active_id == Some(item.id);
                self.render_agent_inventory_row(p, item, is_sel, cx)
            })
            .collect();

        let show_absent = self.runtime.agent_show_uninstalled;
        let toggle_absent_lbl = match (loc, show_absent) {
            (UiLocale::ZhCn, false) => format!("未安装 ({absent_total})"),
            (UiLocale::ZhCn, true) => format!("隐藏未装 ({absent_total})"),
            (UiLocale::EnUs, false) => format!("Absent ({absent_total})"),
            (UiLocale::EnUs, true) => format!("Hide ({absent_total})"),
        };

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
                    .p(ui_length(12.0))
                    .border_b_1()
                    .border_color(p.border_subtle.to_hsla())
                    .flex()
                    .flex_col()
                    .gap(ui_length(8.0))
                    .child(self.agent_search_input.clone())
                    .child(segmented_pill_group(
                        p,
                        "agent-inv-filter-group",
                        filter.index(),
                        true,
                        filter_pills,
                    ))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(6.0))
                            .child(
                                div()
                                    .text_size(ui_length(11.0))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child(match loc {
                                        UiLocale::ZhCn => format!("{} 款 Agent", filtered.len()),
                                        UiLocale::EnUs => format!("{} agents", filtered.len()),
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .px(ui_length(6.5))
                                    .py(ui_length(1.5))
                                    .rounded(ui_length(5.0))
                                    .bg(p.secondary)
                                    .font_family("monospace")
                                    .text_size(ui_length(10.6))
                                    .text_color(p.muted.to_hsla())
                                    .child(format_bytes(filtered_bytes)),
                            ),
                    ),
            )
            .child(
                div()
                    .id("agents-left-list-scroll")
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
                            .py(ui_length(32.0))
                            .px(ui_length(12.0))
                            .text_size(ui_length(12.0))
                            .text_color(p.subtle_text.to_hsla())
                            .child(loc.tr(
                                "没有匹配当前筛选条件的 Agent，可点击底部查看未安装列表或重新扫描。",
                                "No agents match the active filter. Toggle Absent or click Rescan.",
                            ))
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
                    .gap(ui_length(6.0))
                    .child(button_with_spinner(
                        "agents-rail-rescan-btn",
                        p,
                        if self.runtime.agents_scanning {
                            loc.tr("扫描中…", "Scanning…")
                        } else {
                            loc.tr("重新扫描", "Rescan")
                        },
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Refresh),
                        self.runtime.agents_scanning,
                        false,
                        self.runtime.agents_scanning,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.rescan_agent_inventory_async(true, cx);
                        }),
                    ))
                    .when(filter == AgentInventoryFilter::All && absent_total > 0, |bar| {
                        bar.child(button(
                            "agents-rail-toggle-absent-btn",
                            p,
                            toggle_absent_lbl,
                            ButtonVariant::Ghost,
                            ButtonSize::Small,
                            Some(if show_absent {
                                IconName::EyeOff
                            } else {
                                IconName::Eye
                            }),
                            show_absent,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.runtime.agent_show_uninstalled =
                                    !this.runtime.agent_show_uninstalled;
                                cx.notify();
                            }),
                        ))
                    }),
            );

        let right_detail = div()
            .id("agents-right-detail-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py(ui_length(24.0))
            .px(ui_length(layout.detail_padding()))
            .child(match active_item {
                Some(item) => self.render_agent_detail_pane(p, item, cx).into_any_element(),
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
                        IconName::Terminal,
                        loc.tr(
                            "自动扫描 CLI 与桌面 AI Agent 命令及用户目录",
                            "Scan CLI & Desktop AI Agent Binaries and Data",
                        ),
                        loc.tr(
                            "支持 Claude Code、Codex、Gemini、Kimi Code CLI、OpenCode、Pi、OMP、OpenClaw 等 22 款主流 Agent 的检出、卸载与分级缓存清理。",
                            "Inspect binaries, uninstallation, and safe storage cleanup across 22 mainstream coding agents.",
                        ),
                    ))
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

    fn render_agent_inventory_row(
        &self,
        p: &ThemePalette,
        item: &AgentInventoryItem,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let agent_id = item.id;
        let title = item.id.display_name();

        let dot_color = match item.presence {
            AgentPresence::Installed => p.success_bright,
            AgentPresence::ResidualDataOnly => p.warning,
            AgentPresence::NotInstalled => p.subtle_text,
        };

        let (badge_text, badge_fg, badge_bg) = match item.presence {
            AgentPresence::Installed => {
                if let Some(ver) = item.active_version() {
                    (format!("v{ver}"), p.secondary_foreground, p.secondary)
                } else {
                    (
                        loc.tr("已安装", "Installed").to_string(),
                        p.success_bright,
                        p.success_bright.alpha(0.14),
                    )
                }
            }
            AgentPresence::ResidualDataOnly => (
                loc.tr("残留", "Residual").to_string(),
                p.warning,
                p.warning.alpha(0.14),
            ),
            AgentPresence::NotInstalled => (
                loc.tr("未安装", "Absent").to_string(),
                p.subtle_text,
                p.secondary,
            ),
        };

        let sub_left = match item.presence {
            AgentPresence::Installed => item
                .primary_channel()
                .map(|c| c.label_localized(loc))
                .unwrap_or_else(|| loc.tr("已安装", "Installed")),
            AgentPresence::ResidualDataOnly => loc.tr("仅用户目录残留", "Residual data only"),
            AgentPresence::NotInstalled => {
                if item.id.is_cli_centric() {
                    "CLI Agent"
                } else {
                    "Desktop / IDE"
                }
            }
        };
        let subtitle = if item.total_data_bytes > 0 {
            format!("{sub_left} · {}", format_bytes(item.total_data_bytes))
        } else {
            sub_left.to_string()
        };

        let sel_bg = p.selection;
        let hover_bg = p.hover;
        let accent = p.accent;
        let border_sel = p.accent.alpha(0.45);
        let text_c = p.text;
        let muted_c = p.muted;

        let on_select = cx.listener(move |this, _, _, cx| {
            this.runtime.selected_managed_agent = Some(agent_id);
            cx.notify();
        });

        with_focus_visible(move |show_focus| {
            div()
                .id(SharedString::from(format!(
                    "agent-inv-row-{}",
                    agent_id.as_str()
                )))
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
                        .gap(ui_length(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(ui_length(6.5))
                                .child(status_dot(dot_color, None, false))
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
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .px(ui_length(6.5))
                                .py(ui_length(1.0))
                                .rounded(ui_length(5.0))
                                .bg(badge_bg)
                                .font_family("monospace")
                                .text_size(ui_length(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(badge_fg.to_hsla())
                                .child(badge_text),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .pl(ui_length(13.5))
                        .text_size(ui_length(11.3))
                        .text_color(muted_c.to_hsla())
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(subtitle),
                )
                .into_any_element()
        })
        .into_any_element()
    }

    fn render_agent_detail_pane(
        &self,
        p: &ThemePalette,
        item: &AgentInventoryItem,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let agent_id = item.id;
        let is_cli = agent_id.is_cli_centric();
        let header_icon = if is_cli {
            IconName::Terminal
        } else {
            IconName::Cpu
        };

        let busy_state = self.runtime.busy_agent_action;
        let any_busy = busy_state.is_some();
        let is_uninstalling = busy_state == Some((agent_id, AgentActionBusyKind::Uninstalling));
        let is_cleaning = busy_state == Some((agent_id, AgentActionBusyKind::Cleaning));

        let (status_label, status_color) = match item.presence {
            AgentPresence::Installed => (
                item.primary_channel()
                    .map(|c| c.label_localized(loc))
                    .unwrap_or_else(|| loc.tr("已安装", "Installed"))
                    .to_string(),
                p.accent,
            ),
            AgentPresence::ResidualDataOnly => (
                loc.tr("仅残留用户数据", "Residual Data Only").to_string(),
                p.warning,
            ),
            AgentPresence::NotInstalled => {
                (loc.tr("未安装", "Not Installed").to_string(), p.subtle_text)
            }
        };

        let channel_badge = div()
            .flex_none()
            .whitespace_nowrap()
            .px(ui_length(8.5))
            .py(ui_length(2.5))
            .rounded(ui_length(6.0))
            .bg(status_color.alpha(0.14))
            .border_1()
            .border_color(status_color.alpha(0.28).to_hsla())
            .text_size(ui_length(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(status_color.to_hsla())
            .child(status_label);

        let version_badge = item.active_version().map(|ver| {
            div()
                .flex_none()
                .whitespace_nowrap()
                .px(ui_length(7.5))
                .py(ui_length(2.0))
                .rounded(ui_length(5.5))
                .bg(p.secondary)
                .font_family("monospace")
                .text_size(ui_length(11.0))
                .text_color(p.secondary_foreground.to_hsla())
                .child(format!("v{ver}"))
        });

        // Card 1: Agent Overview & Lifecycle Header Card
        let header_card = surface_card(
            p,
            14.0,
            p.border,
            div()
                .w_full()
                .min_w_0()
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
                        .gap(ui_length(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(ui_length(240.0))
                                .overflow_hidden()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_length(8.0))
                                .child(
                                    div()
                                        .w(ui_length(32.0))
                                        .h(ui_length(32.0))
                                        .flex_none()
                                        .rounded(ui_length(9.0))
                                        .bg(status_color.alpha(0.13))
                                        .border_1()
                                        .border_color(status_color.alpha(0.24).to_hsla())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(svg_icon(header_icon, 15.0, status_color)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(ui_length(18.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.text.to_hsla())
                                        .line_clamp(1)
                                        .text_ellipsis()
                                        .child(agent_id.display_name()),
                                )
                                .child(channel_badge)
                                .when_some(version_badge, |r, vb| r.child(vb)),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_length(6.0))
                                .when_some(agent_id.linked_adapter(), |row, adapter_id| {
                                    row.child(button(
                                        "agent-detail-linked-assets-btn",
                                        p,
                                        loc.tr("Skills / MCP", "Skills / MCP"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Layers),
                                        false,
                                        false,
                                        None,
                                        cx.listener(move |this, _, window, cx| {
                                            this.open_agent_batch_modal(adapter_id, window, cx);
                                        }),
                                    ))
                                })
                                .when(item.can_uninstall_binary, |row| {
                                    row.child(button_with_spinner(
                                        "agent-detail-uninstall-btn",
                                        p,
                                        if is_uninstalling {
                                            loc.tr("卸载中…", "Uninstalling…")
                                        } else {
                                            loc.tr("卸载", "Uninstall")
                                        },
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Trash),
                                        is_uninstalling,
                                        false,
                                        any_busy,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.runtime.agent_uninstall_purge_data = false;
                                            this.active_modal =
                                                Some(ActiveModal::ConfirmUninstallAgent {
                                                    agent: agent_id,
                                                });
                                            cx.notify();
                                        }),
                                    ))
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui_length(12.5))
                        .line_height(ui_length(19.5))
                        .text_color(p.muted.to_hsla())
                        .child(agent_id.summary_localized(loc)),
                )
                .when(item.binaries.len() > 1, |col| {
                    let shadows = item
                        .binaries
                        .iter()
                        .enumerate()
                        .map(|(i, b)| {
                            let tag = if i == 0 {
                                loc.tr("当前生效", "Active")
                            } else {
                                loc.tr("被遮蔽", "Shadowed")
                            };
                            format!(
                                "[{tag}] {} ({})",
                                self.paths.shorten_home(&b.path),
                                b.channel.label_localized(loc)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("  ·  ");
                    col.child(
                        div()
                            .w_full()
                            .px(ui_length(10.0))
                            .py(ui_length(7.5))
                            .rounded(ui_length(7.0))
                            .bg(p.warning.alpha(0.10))
                            .border_1()
                            .border_color(p.warning.alpha(0.32).to_hsla())
                            .flex()
                            .items_center()
                            .gap(ui_length(7.0))
                            .child(svg_icon(IconName::Warning, 13.5, p.warning))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(ui_length(11.3))
                                    .text_color(p.warning.to_hsla())
                                    .child(match loc {
                                        UiLocale::ZhCn => {
                                            format!("检测到多处同名可执行文件：{shadows}")
                                        }
                                        UiLocale::EnUs => {
                                            format!("Multiple executables detected in PATH: {shadows}")
                                        }
                                    }),
                            ),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .pt(ui_length(10.0))
                        .border_t_1()
                        .border_color(p.border_subtle.to_hsla())
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(ui_length(8.0))
                        .child(if let Some(primary) = item.primary_binary() {
                            let bin_str = primary.path.display().to_string();
                            let short_bin = self.paths.shorten_home(&primary.path);
                            let bin_parent = primary
                                .path
                                .parent()
                                .map(|d| d.to_path_buf())
                                .unwrap_or_else(|| primary.path.clone());
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(ui_length(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(ui_length(200.0))
                                        .flex()
                                        .items_center()
                                        .gap(ui_length(6.0))
                                        .child(
                                            div().flex_none().child(svg_icon(
                                                IconName::Terminal,
                                                13.0,
                                                p.subtle_text,
                                            )),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .font_family("monospace")
                                                .text_size(ui_length(11.5))
                                                .text_color(p.subtle_text.to_hsla())
                                                .truncate()
                                                .child(short_bin),
                                        )
                                        .child(div().flex_none().child(button(
                                            "agent-copy-bin-path-btn",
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
                                                    bin_str.clone(),
                                                ));
                                                let msg = this.ui_prefs.locale.tr(
                                                    "已复制可执行文件路径",
                                                    "Copied executable path",
                                                );
                                                this.show_toast_toned(msg, ToastTone::Info, cx);
                                            }),
                                        ))),
                                )
                                .child(button(
                                    "agent-open-bin-dir-btn",
                                    p,
                                    loc.tr("打开命令目录", "Open Bin Folder"),
                                    ButtonVariant::Ghost,
                                    ButtonSize::Small,
                                    Some(IconName::FolderOpen),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_path_in_system(&bin_parent, cx);
                                    }),
                                ))
                                .into_any_element()
                        } else {
                            let cmd_hint = agent_id
                                .cli_binary_names()
                                .first()
                                .copied()
                                .unwrap_or(agent_id.as_str());
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_length(6.0))
                                .child(svg_icon(IconName::Info, 13.0, p.subtle_text))
                                .child(
                                    div()
                                        .text_size(ui_length(11.5))
                                        .text_color(p.subtle_text.to_hsla())
                                        .child(match (loc, item.presence) {
                                            (UiLocale::ZhCn, AgentPresence::ResidualDataOnly) => {
                                                format!("未检出 `{cmd_hint}` 命令（程序已卸载，下方用户目录仍有历史数据残留）")
                                            }
                                            (UiLocale::EnUs, AgentPresence::ResidualDataOnly) => {
                                                format!("Executable `{cmd_hint}` not found (residual user directories remain below)")
                                            }
                                            (UiLocale::ZhCn, _) => {
                                                format!("本机尚未安装 `{cmd_hint}` 可执行命令")
                                            }
                                            (UiLocale::EnUs, _) => {
                                                format!("Executable `{cmd_hint}` is not installed on this machine")
                                            }
                                        }),
                                )
                                .into_any_element()
                        }),
                ),
        );

        // Card 2: User Directories & Storage Breakdown Card
        let mut path_rows: Vec<AnyElement> = Vec::new();
        for (idx, dp) in item.data_paths.iter().enumerate() {
            let cat_color = match dp.category {
                AgentDataCategory::ConfigAndAuth => p.accent,
                AgentDataCategory::CacheAndLogs => p.warning,
                AgentDataCategory::HistoryAndSessions => p.secondary_foreground,
                AgentDataCategory::RuntimePackages => p.muted,
                AgentDataCategory::WorkspaceData => p.success_bright,
            };
            let label = match loc {
                UiLocale::ZhCn => dp.label_zh.clone(),
                UiLocale::EnUs => dp.label_en.clone(),
            };
            let short_p = self.paths.shorten_home(&dp.path);
            let full_p = dp.path.display().to_string();
            let open_target = if dp.is_file {
                dp.path
                    .parent()
                    .map(|d| d.to_path_buf())
                    .unwrap_or_else(|| dp.path.clone())
            } else {
                dp.path.clone()
            };
            let exists = dp.exists;
            let size_label = if exists {
                format_bytes(dp.size_bytes)
            } else {
                loc.tr("未创建", "Absent").to_string()
            };

            path_rows.push(
                div()
                    .w_full()
                    .px(ui_length(12.0))
                    .py(ui_length(9.0))
                    .rounded(ui_length(9.0))
                    .border_1()
                    .border_color(p.border_subtle.to_hsla())
                    .bg(p.panel.alpha(0.55))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(ui_length(220.0))
                            .flex()
                            .flex_col()
                            .gap(ui_length(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(7.0))
                                    .child(
                                        div()
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .px(ui_length(6.5))
                                            .py(ui_length(1.5))
                                            .rounded(ui_length(4.5))
                                            .bg(cat_color.alpha(0.13))
                                            .text_size(ui_length(10.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cat_color.to_hsla())
                                            .child(dp.category.label_localized(loc)),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(ui_length(12.3))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if exists {
                                                p.text.to_hsla()
                                            } else {
                                                p.subtle_text.to_hsla()
                                            })
                                            .line_clamp(1)
                                            .text_ellipsis()
                                            .child(label),
                                    ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .font_family("monospace")
                                    .text_size(ui_length(11.2))
                                    .text_color(p.subtle_text.to_hsla())
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .child(short_p),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(ui_length(6.0))
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .px(ui_length(7.0))
                                    .py(ui_length(1.5))
                                    .rounded(ui_length(5.0))
                                    .bg(p.secondary)
                                    .font_family("monospace")
                                    .text_size(ui_length(11.0))
                                    .text_color(if exists {
                                        p.text.to_hsla()
                                    } else {
                                        p.subtle_text.to_hsla()
                                    })
                                    .child(size_label),
                            )
                            .child(button(
                                ("agent-copy-data-path", idx),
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
                                        full_p.clone(),
                                    ));
                                    let msg = this
                                        .ui_prefs
                                        .locale
                                        .tr("已复制目录路径", "Copied directory path");
                                    this.show_toast_toned(msg, ToastTone::Info, cx);
                                }),
                            ))
                            .child(button(
                                ("agent-open-data-path", idx),
                                p,
                                loc.tr("打开", "Open"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::FolderOpen),
                                false,
                                !exists,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.open_path_in_system(&open_target, cx);
                                }),
                            )),
                    )
                    .into_any_element(),
            );
        }

        let storage_card = surface_card(
            p,
            14.0,
            p.border,
            div()
                .w_full()
                .min_w_0()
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
                                        .child(loc.tr(
                                            "用户目录与存储分布",
                                            "User Directories & Storage Breakdown",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(ui_length(11.3))
                                        .text_color(p.subtle_text.to_hsla())
                                        .child(loc.tr(
                                            "按配置凭证、缓存日志、历史会话与运行时包无重叠拆分统计",
                                            "Non-overlapping footprint split across config, caches, sessions, and runtimes",
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .px(ui_length(8.5))
                                .py(ui_length(2.5))
                                .rounded(ui_length(6.0))
                                .bg(p.secondary)
                                .font_family("monospace")
                                .text_size(ui_length(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text.to_hsla())
                                .child(match loc {
                                    UiLocale::ZhCn => {
                                        format!("总占用 {}", format_bytes(item.total_data_bytes))
                                    }
                                    UiLocale::EnUs => {
                                        format!("Total {}", format_bytes(item.total_data_bytes))
                                    }
                                }),
                        ),
                )
                .children(path_rows),
        );

        // Card 3: Two-Tier Data Cleanup & Execution Log Card
        let include_sessions = self.runtime.agent_clean_include_sessions;
        let slim_reclaimable = if include_sessions {
            item.reclaimable_with_sessions_bytes
        } else {
            item.reclaimable_slim_bytes
        };
        let slim_btn_label = if is_cleaning {
            loc.tr("清理中…", "Cleaning…").to_string()
        } else {
            match loc {
                UiLocale::ZhCn => {
                    format!("清理缓存与日志（释放 {}）", format_bytes(slim_reclaimable))
                }
                UiLocale::EnUs => {
                    format!(
                        "Clean Cache & Logs (Free {})",
                        format_bytes(slim_reclaimable)
                    )
                }
            }
        };

        let last_outcome: Option<&AgentActionOutcome> =
            self.runtime.agent_action_outcomes.get(&agent_id);

        let cleanup_card = surface_card(
            p,
            14.0,
            p.border,
            div()
                .w_full()
                .min_w_0()
                .p(ui_length(18.0))
                .flex()
                .flex_col()
                .gap(ui_length(14.0))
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
                                        .child(loc.tr(
                                            "用户数据清理与重置",
                                            "User Data Cleanup & Reset",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(ui_length(11.3))
                                        .text_color(p.subtle_text.to_hsla())
                                        .child(loc.tr(
                                            "常规瘦身严格保留 OAuth / API 凭证、配置文件与 Skills 挂载；完全重置前自动备份核心配置",
                                            "Safe slimming preserves credentials, configs, and Skills; Full Reset snapshots configs first",
                                        )),
                                ),
                        )
                        .child(button_with_spinner(
                            "agent-clean-slim-btn",
                            p,
                            slim_btn_label,
                            ButtonVariant::Primary,
                            ButtonSize::Small,
                            Some(IconName::ShieldCheck),
                            is_cleaning,
                            false,
                            any_busy || slim_reclaimable == 0,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.trigger_clean_agent_slim_ui(agent_id, cx);
                            }),
                        )),
                )
                .child(ergonomic_switch_tile(
                    p,
                    SharedString::from(format!("agent-clean-sessions-switch-{}", agent_id.as_str())),
                    include_sessions,
                    any_busy,
                    loc.tr(
                        "常规瘦身时一并清理历史会话与对话记录",
                        "Also remove conversation history & session databases during slimming",
                    ),
                    loc.tr(
                        "包含 history.jsonl、history.db、sessions/ 等本地对话记录（仍保留登录态与设置）",
                        "Includes local transcripts and session SQLite stores while keeping login & settings intact",
                    ),
                    Some(
                        format_bytes(
                            item.reclaimable_with_sessions_bytes
                                .saturating_sub(item.reclaimable_slim_bytes),
                        )
                        .into(),
                    ),
                    cx.listener(|this, _, _, cx| {
                        this.runtime.agent_clean_include_sessions =
                            !this.runtime.agent_clean_include_sessions;
                        cx.notify();
                    }),
                ))
                .child(
                    div()
                        .w_full()
                        .pt(ui_length(12.0))
                        .border_t_1()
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
                                .flex()
                                .flex_col()
                                .gap(ui_length(2.0))
                                .child(
                                    div()
                                        .text_size(ui_length(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text.to_hsla())
                                        .child(loc.tr(
                                            "完全重置全部用户数据",
                                            "Reset All User Configuration & Data",
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(ui_length(11.2))
                                        .text_color(p.subtle_text.to_hsla())
                                        .child(loc.tr(
                                            "清空配置、凭证与全部状态目录（自动解绑技能符号链接，绝不误删统一仓库或工作区源码）",
                                            "Wipes config, auth, and state folders (unlinks skill symlinks safely without touching Preen store)",
                                        )),
                                ),
                        )
                        .child(button(
                            "agent-full-reset-btn",
                            p,
                            loc.tr("重置用户数据…", "Reset User Data…"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Trash),
                            false,
                            any_busy || item.total_data_bytes == 0,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.active_modal =
                                    Some(ActiveModal::ConfirmResetAgentData { agent: agent_id });
                                cx.notify();
                            }),
                        )),
                )
                .when_some(last_outcome, |col, out| {
                    let out_dot = if out.ok { p.success_bright } else { p.danger };
                    let summary = match loc {
                        UiLocale::ZhCn => out.summary_zh.clone(),
                        UiLocale::EnUs => out.summary_en.clone(),
                    };
                    let mut body_lines = Vec::new();
                    for cmd in &out.executed_commands {
                        body_lines.push(format!("$ {cmd}"));
                    }
                    if !out.output_log.trim().is_empty() {
                        body_lines.push(out.output_log.trim().to_string());
                    }
                    let log_text = body_lines.join("\n");
                    let log_for_copy = if log_text.is_empty() {
                        summary.clone()
                    } else {
                        format!("{summary}\n{log_text}")
                    };

                    col.child(
                        div()
                            .w_full()
                            .pt(ui_length(12.0))
                            .border_t_1()
                            .border_color(p.border_subtle.to_hsla())
                            .flex()
                            .flex_col()
                            .gap(ui_length(8.0))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(ui_length(8.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(7.0))
                                            .child(status_dot(out_dot, None, false))
                                            .child(
                                                div()
                                                    .text_size(ui_length(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text.to_hsla())
                                                    .child(summary),
                                            ),
                                    )
                                    .child(button(
                                        "agent-copy-outcome-log-btn",
                                        p,
                                        loc.tr("复制日志", "Copy Log"),
                                        ButtonVariant::Ghost,
                                        ButtonSize::Small,
                                        Some(IconName::Copy),
                                        false,
                                        false,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                log_for_copy.clone(),
                                            ));
                                            let msg = this
                                                .ui_prefs
                                                .locale
                                                .tr("已复制执行日志", "Copied execution log");
                                            this.show_toast_toned(msg, ToastTone::Info, cx);
                                        }),
                                    )),
                            )
                            .when(!log_text.is_empty(), |c| {
                                c.child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .rounded(ui_length(9.0))
                                        .border_1()
                                        .border_color(p.border_subtle.to_hsla())
                                        .bg(p.console_bg)
                                        .p(ui_length(12.0))
                                        .font_family("monospace")
                                        .text_size(ui_length(11.3))
                                        .line_height(ui_length(17.5))
                                        .text_color(p.text.alpha(0.90).to_hsla())
                                        .child(log_text),
                                )
                            }),
                    )
                }),
        );

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(ui_length(16.0))
            .child(header_card)
            .child(storage_card)
            .child(cleanup_card)
    }

    pub(super) fn render_confirm_uninstall_agent_modal(
        &self,
        p: &ThemePalette,
        agent: ManagedAgentId,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let name = agent.display_name();
        let purge = self.runtime.agent_uninstall_purge_data;
        let item_opt = self.runtime.agent_inventory.get(agent);
        let data_bytes = item_opt.map(|i| i.total_data_bytes).unwrap_or(0);

        let plan_note = if let Some(item) = item_opt {
            let dry = plan_or_uninstall_agent(
                &self.paths,
                item,
                AgentUninstallOptions {
                    purge_user_data: purge,
                    dry_run: true,
                },
            );
            if !dry.executed_commands.is_empty() {
                dry.executed_commands.join(" && ")
            } else {
                dry.affected_paths
                    .iter()
                    .map(|p| self.paths.shorten_home(p))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        } else {
            String::new()
        };

        let title = match loc {
            UiLocale::ZhCn => format!("卸载 {name}"),
            UiLocale::EnUs => format!("Uninstall {name}"),
        };

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(14.0))
            .child(
                div()
                    .text_size(ui_length(12.5))
                    .line_height(ui_length(19.0))
                    .text_color(p.muted.to_hsla())
                    .child(loc.tr(
                        "默认仅卸载可执行程序或全局安装包，保留你的配置文件、登录凭证与历史记录。",
                        "By default, only the executable binary or global package is removed while keeping your config and login state.",
                    )),
            )
            .when(!plan_note.is_empty(), |col| {
                col.child(
                    div()
                        .w_full()
                        .rounded(ui_length(8.0))
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .bg(p.console_bg)
                        .px(ui_length(11.0))
                        .py(ui_length(8.0))
                        .font_family("monospace")
                        .text_size(ui_length(11.3))
                        .text_color(p.text.to_hsla())
                        .child(plan_note),
                )
            })
            .child(ergonomic_switch_tile(
                p,
                "agent-uninstall-purge-switch",
                purge,
                false,
                loc.tr(
                    "一并彻底清除用户配置与数据（Purge）",
                    "Also purge user configuration & data folders",
                ),
                loc.tr(
                    "同时清空配置、凭证与缓存目录（自动备份小配置文件，不触碰 Preen 技能仓库）",
                    "Wipes config, credentials, and cache directories (snapshots config files first)",
                ),
                (data_bytes > 0).then(|| format_bytes(data_bytes).into()),
                cx.listener(|this, _, _, cx| {
                    this.runtime.agent_uninstall_purge_data =
                        !this.runtime.agent_uninstall_purge_data;
                    cx.notify();
                }),
            ))
            .child(
                div()
                    .w_full()
                    .pt(ui_length(4.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "agent-uninstall-cancel-btn",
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
                        "agent-uninstall-confirm-btn",
                        p,
                        if purge {
                            loc.tr("卸载并清除数据", "Uninstall & Purge")
                        } else {
                            loc.tr("确认卸载程序", "Uninstall")
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        Some(IconName::Trash),
                        false,
                        false,
                        None,
                        cx.listener(move |this, _, window, cx| {
                            this.confirm_uninstall_agent_ui(agent, window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-uninstall-agent",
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

    pub(super) fn render_confirm_reset_agent_data_modal(
        &self,
        p: &ThemePalette,
        agent: ManagedAgentId,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let name = agent.display_name();
        let bytes = self
            .runtime
            .agent_inventory
            .get(agent)
            .map(|i| i.total_data_bytes)
            .unwrap_or(0);
        let title = match loc {
            UiLocale::ZhCn => format!("重置 {name} 的全部用户数据？"),
            UiLocale::EnUs => format!("Reset All User Data for {name}?"),
        };
        let desc = match loc {
            UiLocale::ZhCn => format!(
                "将清理 {name} 的配置、登录凭证、历史会话与缓存目录（共约 {}）。关键小配置文件会先自动备份至 Preen 数据目录，且不会删除 Preen 统一仓库中的技能或工作区源码。",
                format_bytes(bytes)
            ),
            UiLocale::EnUs => format!(
                "Clears config, login credentials, session history, and caches for {name} (~{}). Small config files are backed up first, and Preen's central skill store and workspaces remain untouched.",
                format_bytes(bytes)
            ),
        };

        alert_dialog_overlay(
            p,
            "alert-reset-agent-data",
            title,
            desc,
            loc.tr("取消", "Cancel"),
            loc.tr("确认重置数据", "Reset Data"),
            true,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
            cx.listener(move |this, _, window, cx| {
                this.confirm_reset_agent_data_ui(agent, window, cx);
            }),
        )
        .into_any_element()
    }
}

pub(super) fn carry_forward_probed_versions(
    prev: &AgentInventorySnapshot,
    next: &mut AgentInventorySnapshot,
) {
    for item in &mut next.items {
        if item.presence != AgentPresence::Installed {
            continue;
        }
        let Some(old) = prev.get(item.id) else {
            continue;
        };
        if let (Some(first_bin), Some(old_ver)) = (item.binaries.first_mut(), old.active_version())
            && first_bin.version.is_none()
        {
            first_bin.version = Some(old_ver.to_string());
        }
    }
}
