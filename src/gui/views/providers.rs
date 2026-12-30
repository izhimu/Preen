//! View 5: AI Providers & Live Quota Workbench (`PrimaryView::Providers`) — 100% bilingual
//! left `286px` searchable 2-line subscription/API pool list with live health/cooldown badges,
//! 1-click starter preset initializer, and right 3-card detail workbench:
//! 1. Live Quota & Cooldown Card (`animated_progress_bar`, 1-click `Healthy`/`Low`/`Exhausted`,
//!    `Cooldown 30m`/`2h`/`Clear`, optional local `probe_command` runner, and CLI report snippet).
//! 2. Model Roster & Independent Model Cooldown Card (role tags `fast`/`design`/`code`/`review`,
//!    priority adjustment `-5`/`+5`, and per-model 429 cooldown toggle without blocking siblings).
//! 3. Bound Host CLI Agents Matrix (toggles which installed CLI agents can use this provider).

use std::time::Duration;

use chrono::Utc;
use gpui::{AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*};
use perch_ui::{
    Color, IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, animated_progress_bar, button, button_with_spinner, empty_state,
        ergonomic_switch_tile, segmented_pill_group, status_dot, surface_card,
    },
    icons::svg_icon,
    ui_length,
};

use crate::{
    core::{
        agent_manager::{AgentPresence, ManagedAgentId},
        provider_quota::{
            ProviderConfig, QuotaHealthLevel, QuotaLedger, QuotaWindowKind, format_countdown,
            parse_compact_duration, run_provider_probe_command,
        },
    },
    gui::{
        state::{ActiveModal, ProviderListFilter, ToastTone, UiLocale},
        views::{PreenAppView, centered_segmented_pill_item, ellipsize_single_line},
    },
};

impl PreenAppView {
    pub(super) fn filtered_providers(&self, cx: &Context<Self>) -> Vec<(String, ProviderConfig)> {
        let query = self
            .provider_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        let filter = self.runtime.provider_filter;

        self.config
            .providers
            .iter()
            .filter(|(id, _)| filter.matches(self.runtime.quota_ledger.providers.get(*id)))
            .filter(|(id, pcfg)| {
                if query.is_empty() {
                    return true;
                }
                id.to_ascii_lowercase().contains(&query)
                    || pcfg.name.to_ascii_lowercase().contains(&query)
                    || self.config.models.iter().any(|(mid, m)| {
                        m.provider == **id && mid.to_ascii_lowercase().contains(&query)
                    })
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn set_provider_health_ui(
        &mut self,
        provider_id: &str,
        level: QuotaHealthLevel,
        pct: Option<u8>,
        cx: &mut Context<Self>,
    ) {
        let now = Utc::now();
        let loc = self.ui_prefs.locale;
        let res = QuotaLedger::update_locked(&self.paths, |q| {
            q.report_provider_quota(provider_id, Some(level), pct, None, None, now)
        });
        match res {
            Ok(_) => {
                self.runtime.quota_ledger =
                    QuotaLedger::load_or_default(&self.paths).unwrap_or_default();
                let msg = match loc {
                    UiLocale::ZhCn => format!(
                        "已更新 `{provider_id}` 状态为 {}",
                        level.label_localized(loc)
                    ),
                    UiLocale::EnUs => format!(
                        "Updated `{provider_id}` status to {}",
                        level.label_localized(loc)
                    ),
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(e) => self.show_toast_toned(e.to_string(), ToastTone::Error, cx),
        }
    }

    fn set_provider_cooldown_ui(
        &mut self,
        provider_id: &str,
        dur_str: &str,
        cx: &mut Context<Self>,
    ) {
        let Ok(dur) = parse_compact_duration(dur_str) else {
            return;
        };
        let now = Utc::now();
        let loc = self.ui_prefs.locale;
        if let Err(e) = QuotaLedger::update_locked(&self.paths, |q| {
            q.set_provider_cooldown(provider_id, dur, Some("Manual UI cooldown".into()), now)
        }) {
            self.show_toast_toned(e.to_string(), ToastTone::Error, cx);
            return;
        }
        self.runtime.quota_ledger = QuotaLedger::load_or_default(&self.paths).unwrap_or_default();
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => {
                    format!("已将 `{provider_id}` 标记冷却 {dur_str}，角色路由将自动切换备选")
                }
                UiLocale::EnUs => {
                    format!("Placed `{provider_id}` on {dur_str} cooldown (auto-fallback active)")
                }
            },
            ToastTone::Warning,
            cx,
        );
    }

    fn clear_target_cooldown_ui(&mut self, target_id: &str, cx: &mut Context<Self>) {
        let now = Utc::now();
        let loc = self.ui_prefs.locale;
        let _ = QuotaLedger::update_locked(&self.paths, |q| Ok(q.clear_cooldown(target_id, now)));
        self.runtime.quota_ledger = QuotaLedger::load_or_default(&self.paths).unwrap_or_default();
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已解除 `{target_id}` 的冷却或耗尽限制"),
                UiLocale::EnUs => format!("Cleared cooldown/exhaustion for `{target_id}`"),
            },
            ToastTone::Success,
            cx,
        );
    }

    fn toggle_model_cooldown_ui(&mut self, model_id: &str, cx: &mut Context<Self>) {
        let now = Utc::now();
        let is_cd = self
            .runtime
            .quota_ledger
            .models
            .get(model_id)
            .is_some_and(|m| m.is_on_cooldown(now));
        if is_cd {
            self.clear_target_cooldown_ui(model_id, cx);
        } else {
            let dur = parse_compact_duration("45m").unwrap();
            let loc = self.ui_prefs.locale;
            let _ = QuotaLedger::update_locked(&self.paths, |q| {
                q.set_model_cooldown(model_id, dur, Some("429 rate limit".into()), now)
            });
            self.runtime.quota_ledger =
                QuotaLedger::load_or_default(&self.paths).unwrap_or_default();
            self.show_toast_toned(
                match loc {
                    UiLocale::ZhCn => {
                        format!("模型 `{model_id}` 已独立冷却 45m（不影响同供应商其他模型）")
                    }
                    UiLocale::EnUs => format!(
                        "Model `{model_id}` cooled down for 45m (sibling models unaffected)"
                    ),
                },
                ToastTone::Warning,
                cx,
            );
        }
    }

    fn adjust_model_priority_ui(&mut self, model_id: &str, delta: i16, cx: &mut Context<Self>) {
        if let Some(mcfg) = self.config.models.get_mut(model_id) {
            let next = (mcfg.priority as i16 + delta).clamp(10, 100) as u16;
            mcfg.priority = next;
            let _ = self.config.save(&self.paths);
            cx.notify();
        }
    }

    fn toggle_provider_bound_agent_ui(
        &mut self,
        provider_id: &str,
        agent: ManagedAgentId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(pcfg) = self.config.providers.get_mut(provider_id) {
            if enabled {
                pcfg.bound_agents.insert(agent);
            } else {
                pcfg.bound_agents.remove(&agent);
            }
            let _ = self.config.save(&self.paths);
            cx.notify();
        }
    }

    pub(super) fn trigger_provider_probe_ui(&mut self, provider_id: &str, cx: &mut Context<Self>) {
        if self.runtime.probing_provider.is_some() {
            return;
        }
        let Some(cmd) = self
            .config
            .providers
            .get(provider_id)
            .and_then(|p| p.probe_command.clone())
        else {
            return;
        };
        let pid = provider_id.to_string();
        self.runtime.probing_provider = Some(pid.clone());
        cx.notify();

        let paths = self.paths.clone();
        cx.spawn(async move |view, cx| {
            let pid_bg = pid.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    run_provider_probe_command(&paths, &pid_bg, &cmd, Duration::from_secs(8))
                })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.probing_provider = None;
                this.runtime.quota_ledger =
                    QuotaLedger::load_or_default(&this.paths).unwrap_or_default();
                let loc = this.ui_prefs.locale;
                match res {
                    Ok(st) => {
                        let msg = match loc {
                            UiLocale::ZhCn => format!(
                                "`{pid}` 额度探针刷新成功：{}",
                                st.level.label_localized(loc)
                            ),
                            UiLocale::EnUs => format!(
                                "Refreshed `{pid}` quota: {}",
                                st.level.label_localized(loc)
                            ),
                        };
                        this.show_toast_toned(msg, ToastTone::Success, cx);
                    }
                    Err(e) => {
                        this.show_toast_toned(e.to_string(), ToastTone::Error, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn render_providers_view(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let filter = self.runtime.provider_filter;
        let filtered = self.filtered_providers(cx);
        let now = Utc::now();

        let active_id = self
            .runtime
            .selected_provider
            .as_ref()
            .filter(|sel| filtered.iter().any(|(id, _)| id == *sel))
            .cloned()
            .or_else(|| filtered.first().map(|(id, _)| id.clone()));

        let selected_pair = active_id
            .as_ref()
            .and_then(|id| filtered.iter().find(|(k, _)| k == id));

        let filter_pills: Vec<AnyElement> = ProviderListFilter::ALL
            .into_iter()
            .map(|f| {
                centered_segmented_pill_item(
                    p,
                    ("provider-filter-pill", f.index()),
                    f.label_localized(loc),
                    filter == f,
                    6.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.provider_filter = f;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let list_rows: Vec<AnyElement> = filtered
            .iter()
            .map(|(id, pcfg)| {
                let is_sel = active_id.as_deref() == Some(id.as_str());
                self.render_provider_list_row(p, id, pcfg, is_sel, now, cx)
            })
            .collect();

        let total_cnt = self.config.providers.len();
        let healthy_cnt = self
            .config
            .providers
            .keys()
            .filter(|id| {
                !self
                    .runtime
                    .quota_ledger
                    .providers
                    .get(*id)
                    .is_some_and(|st| {
                        st.is_on_cooldown(now) || st.level == QuotaHealthLevel::Exhausted
                    })
            })
            .count();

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
                    .child(self.provider_search_input.clone())
                    .child(segmented_pill_group(
                        p,
                        "provider-filter-group",
                        filter.index(),
                        true,
                        filter_pills,
                    )),
            )
            .child(
                div()
                    .id("provider-left-list-scroll")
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
                            .flex()
                            .flex_col()
                            .gap(ui_length(10.0))
                            .child(
                                div()
                                    .text_size(ui_length(12.0))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child(if self.config.providers.is_empty() {
                                        loc.tr(
                                            "尚未配置任何供应商，点击右上角「新增供应商」创建。",
                                            "No providers configured yet. Click \"Add Provider\" to create one.",
                                        )
                                    } else {
                                        loc.tr(
                                            "没有匹配当前筛选条件的供应商。",
                                            "No providers match the current filter.",
                                        )
                                    }),
                            )
                            .when(self.config.providers.is_empty(), |col| {
                                col.child(button(
                                    "provider-rail-add-btn",
                                    p,
                                    loc.tr("新增供应商", "Add Provider"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Small,
                                    Some(IconName::Plus),
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_provider_editor(None, cx);
                                    }),
                                ))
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
                    .child(
                        div()
                            .text_size(ui_length(11.5))
                            .text_color(p.muted.to_hsla())
                            .child(match loc {
                                UiLocale::ZhCn => format!("可用池 {healthy_cnt}/{total_cnt} · {} 款模型", self.config.models.len()),
                                UiLocale::EnUs => format!("{healthy_cnt}/{total_cnt} pools ready · {} models", self.config.models.len()),
                            }),
                    )
                    .child(button(
                        "provider-reload-quota-btn",
                        p,
                        loc.tr("刷新账本", "Reload"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Refresh),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.runtime.quota_ledger =
                                QuotaLedger::load_or_default(&this.paths).unwrap_or_default();
                            cx.notify();
                        }),
                    )),
            );

        let right_detail = match selected_pair {
            Some((id, pcfg)) => self
                .render_provider_detail_pane(layout, p, id, pcfg, now, cx)
                .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(ui_length(12.0))
                .p(ui_length(32.0))
                .child(empty_state(
                    p,
                    IconName::Activity,
                    loc.tr("AI 供应商与实时额度池", "AI Providers & Live Quota Pools"),
                    loc.tr(
                        "集中管理你的 AI 订阅与 API 额度池（零预设数据），支持模型权重、CLI 轻量上报与 429 自动降级冷却。",
                        "Manage your AI subscription & API quota pools with model role priorities, CLI reporting, and 429 cooldowns.",
                    ),
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_center()
                        .gap(ui_length(10.0))
                        .child(button(
                            "provider-empty-add-btn",
                            p,
                            loc.tr("新增供应商", "Add Provider"),
                            ButtonVariant::Primary,
                            ButtonSize::Normal,
                            Some(IconName::Plus),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.open_provider_editor(None, cx);
                            }),
                        ))
                        .child(button(
                            "provider-empty-import-btn",
                            p,
                            loc.tr("导入配置", "Import Config"),
                            ButtonVariant::Outline,
                            ButtonSize::Normal,
                            Some(IconName::Download),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.prompt_import_providers_toml(cx);
                            }),
                        )),
                )
                .into_any_element(),
        };

        div().size_full().flex().child(left_rail).child(
            div()
                .id("provider-detail-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .overflow_y_scroll()
                .child(right_detail),
        )
    }

    fn render_provider_list_row(
        &self,
        p: &ThemePalette,
        id: &str,
        pcfg: &ProviderConfig,
        selected: bool,
        now: chrono::DateTime<Utc>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let qstate = self.runtime.quota_ledger.providers.get(id);
        let on_cd = qstate.is_some_and(|s| s.is_on_cooldown(now));
        let level = qstate.map(|s| s.level).unwrap_or(QuotaHealthLevel::Unknown);

        let (dot_color, badge_text) = if on_cd {
            let rem = qstate
                .and_then(|s| s.cooldown_until)
                .and_then(|u| format_countdown(u, now))
                .unwrap_or_else(|| "CD".into());
            (p.warning, format!("❄ {rem}"))
        } else {
            match (level, qstate.and_then(|s| s.remaining_pct)) {
                (QuotaHealthLevel::Exhausted, _) => (p.danger, loc.tr("耗尽", "Out").to_string()),
                (QuotaHealthLevel::Low, Some(pct)) => (p.warning, format!("{pct}%")),
                (QuotaHealthLevel::Low, None) => (p.warning, loc.tr("低额", "Low").to_string()),
                (_, Some(pct)) => (p.success_bright, format!("{pct}%")),
                (QuotaHealthLevel::Healthy, None) => {
                    (p.success_bright, loc.tr("充足", "OK").to_string())
                }
                (QuotaHealthLevel::Unknown, None) => {
                    if pcfg.window_kind == QuotaWindowKind::Payg {
                        (p.success_bright, "PAYG".to_string())
                    } else {
                        (p.subtle_text, loc.tr("就绪", "Ready").to_string())
                    }
                }
            }
        };

        let model_cnt = self
            .config
            .models
            .values()
            .filter(|m| m.provider == id)
            .count();
        let window_desc = match pcfg.window_kind {
            QuotaWindowKind::Rolling => match loc {
                UiLocale::ZhCn => format!("{}h 滚动窗口 · {} 模型", pcfg.window_hours, model_cnt),
                UiLocale::EnUs => format!("{}h rolling · {} models", pcfg.window_hours, model_cnt),
            },
            QuotaWindowKind::Monthly => match loc {
                UiLocale::ZhCn => format!("月度周期 · {} 模型", model_cnt),
                UiLocale::EnUs => format!("Monthly · {} models", model_cnt),
            },
            QuotaWindowKind::Payg => match loc {
                UiLocale::ZhCn => format!("按量 API 池 · {} 模型", model_cnt),
                UiLocale::EnUs => format!("Pay-as-you-go · {} models", model_cnt),
            },
        };

        let row_bg = if selected {
            p.selection
        } else {
            Color::TRANSPARENT
        };
        let hover_bg = if selected { p.selection } else { p.hover };
        let border_c = if selected {
            p.accent.alpha(0.45)
        } else {
            Color::TRANSPARENT
        };
        let id_owned = id.to_string();

        div()
            .id(SharedString::from(format!("provider-row-{id}")))
            .w_full()
            .px(ui_length(11.0))
            .py(ui_length(9.0))
            .rounded(ui_length(9.0))
            .border_1()
            .border_color(border_c.to_hsla())
            .bg(row_bg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.runtime.selected_provider = Some(id_owned.clone());
                cx.notify();
            }))
            .flex()
            .flex_col()
            .gap(ui_length(3.5))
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
                            .gap(ui_length(7.0))
                            .child(status_dot(dot_color, None, false))
                            .child(
                                div()
                                    .text_size(ui_length(13.0))
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(p.text.to_hsla())
                                    .truncate()
                                    .child(pcfg.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(ui_length(6.5))
                            .py(ui_length(1.5))
                            .rounded(ui_length(5.0))
                            .bg(p.secondary)
                            .text_size(ui_length(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(dot_color.to_hsla())
                            .child(badge_text),
                    ),
            )
            .child(
                div()
                    .pl(ui_length(14.0))
                    .text_size(ui_length(11.3))
                    .text_color(p.muted.to_hsla())
                    .child(ellipsize_single_line(&window_desc, 34)),
            )
            .into_any_element()
    }

    fn render_provider_detail_pane(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        provider_id: &str,
        pcfg: &ProviderConfig,
        now: chrono::DateTime<Utc>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let qstate = self
            .runtime
            .quota_ledger
            .providers
            .get(provider_id)
            .cloned()
            .unwrap_or_default();
        let on_cd = qstate.is_on_cooldown(now);
        let pct_val = qstate.remaining_pct.unwrap_or(match qstate.level {
            QuotaHealthLevel::Exhausted => 0,
            QuotaHealthLevel::Low => 15,
            QuotaHealthLevel::Healthy | QuotaHealthLevel::Unknown => 100,
        });
        let bar_ratio = f32::from(pct_val) / 100.0;
        let bar_color = if on_cd || qstate.level == QuotaHealthLevel::Low || pct_val < 20 {
            p.warning
        } else if qstate.level == QuotaHealthLevel::Exhausted || pct_val == 0 {
            p.danger
        } else {
            p.accent
        };

        let cli_report_cmd = format!(
            "preen quota report {provider_id} --remaining 75% --resets-in {}h",
            pcfg.window_hours
        );
        let cli_copy = cli_report_cmd.clone();

        let pid_healthy = provider_id.to_string();
        let pid_75 = provider_id.to_string();
        let pid_low = provider_id.to_string();
        let pid_out = provider_id.to_string();
        let pid_cd30 = provider_id.to_string();
        let pid_cd2h = provider_id.to_string();
        let pid_clear = provider_id.to_string();
        let pid_probe = provider_id.to_string();
        let pid_edit = provider_id.to_string();
        let pid_del = provider_id.to_string();
        let pid_add_model = provider_id.to_string();
        let is_probing = self.runtime.probing_provider.as_deref() == Some(provider_id);

        // Card 1: Quota, Progress & 1-Click Cooldown Controls
        let quota_card = surface_card(
            p,
            14.0,
            p.border_subtle,
            div()
                .w_full()
                .p(ui_length(18.0))
                .flex()
                .flex_col()
                .gap(ui_length(14.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(ui_length(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(ui_length(220.0))
                                .overflow_hidden()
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
                                                .text_size(ui_length(17.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.text.to_hsla())
                                                .child(pcfg.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .px(ui_length(7.0))
                                                .py(ui_length(2.0))
                                                .rounded(ui_length(5.0))
                                                .bg(p.secondary)
                                                .font_family("monospace")
                                                .text_size(ui_length(11.0))
                                                .text_color(p.muted.to_hsla())
                                                .child(provider_id.to_string()),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(ui_length(12.0))
                                        .text_color(p.muted.to_hsla())
                                        .child(pcfg.notes.clone().unwrap_or_else(|| {
                                            pcfg.window_kind.label_localized(loc).to_string()
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_length(6.0))
                                .when(pcfg.probe_command.is_some(), |row| {
                                    row.child(button_with_spinner(
                                        "provider-run-probe-btn",
                                        p,
                                        loc.tr("执行额度探针", "Run Probe"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Pulse),
                                        is_probing,
                                        false,
                                        is_probing,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.trigger_provider_probe_ui(&pid_probe, cx);
                                        }),
                                    ))
                                })
                                .child(button(
                                    "provider-edit-btn",
                                    p,
                                    loc.tr("编辑", "Edit"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Edit),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_provider_editor(Some(pid_edit.clone()), cx);
                                    }),
                                ))
                                .child(button(
                                    "provider-delete-btn",
                                    p,
                                    loc.tr("移除", "Remove"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Trash),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.active_modal =
                                            Some(ActiveModal::ConfirmDeleteProvider {
                                                provider_id: pid_del.clone(),
                                            });
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(ui_length(6.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(ui_length(12.0))
                                .child(
                                    div()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text.to_hsla())
                                        .child(if on_cd {
                                            let rem = qstate
                                                .cooldown_until
                                                .and_then(|u| format_countdown(u, now))
                                                .unwrap_or_default();
                                            match loc {
                                                UiLocale::ZhCn => {
                                                    format!("❄ 限流冷却中（剩余 {rem} 自动解锁）")
                                                }
                                                UiLocale::EnUs => format!(
                                                    "❄ Cooldown active ({rem} until auto-unlock)"
                                                ),
                                            }
                                        } else {
                                            format!(
                                                "{} · {}%",
                                                qstate.level.label_localized(loc),
                                                pct_val
                                            )
                                        }),
                                )
                                .child(div().text_color(p.subtle_text.to_hsla()).child(
                                    match qstate.reset_at.and_then(|r| format_countdown(r, now)) {
                                        Some(rem) => match loc {
                                            UiLocale::ZhCn => format!("{rem} 后重置窗口"),
                                            UiLocale::EnUs => format!("Resets in {rem}"),
                                        },
                                        None => pcfg.window_kind.label_localized(loc).to_string(),
                                    },
                                )),
                        )
                        .child(animated_progress_bar(
                            SharedString::from(format!("prov-quota-bar-{provider_id}")),
                            p.secondary,
                            bar_color,
                            bar_ratio,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(ui_length(6.0))
                        .child(button(
                            "prov-btn-healthy",
                            p,
                            loc.tr("设为充足 (100%)", "Healthy (100%)"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Check),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.set_provider_health_ui(
                                    &pid_healthy,
                                    QuotaHealthLevel::Healthy,
                                    Some(100),
                                    cx,
                                );
                            }),
                        ))
                        .child(button(
                            "prov-btn-75",
                            p,
                            "75%",
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            None,
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.set_provider_health_ui(
                                    &pid_75,
                                    QuotaHealthLevel::Healthy,
                                    Some(75),
                                    cx,
                                );
                            }),
                        ))
                        .child(button(
                            "prov-btn-low",
                            p,
                            loc.tr("低额预警 (15%)", "Low (15%)"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Warning),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.set_provider_health_ui(
                                    &pid_low,
                                    QuotaHealthLevel::Low,
                                    Some(15),
                                    cx,
                                );
                            }),
                        ))
                        .child(button(
                            "prov-btn-exhausted",
                            p,
                            loc.tr("已耗尽", "Exhausted"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Stop),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.set_provider_health_ui(
                                    &pid_out,
                                    QuotaHealthLevel::Exhausted,
                                    Some(0),
                                    cx,
                                );
                            }),
                        ))
                        .child(button(
                            "prov-btn-cd30m",
                            p,
                            loc.tr("冷却 30m", "Cooldown 30m"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Clock),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.set_provider_cooldown_ui(&pid_cd30, "30m", cx);
                            }),
                        ))
                        .child(button(
                            "prov-btn-cd2h",
                            p,
                            loc.tr("冷却 2h", "Cooldown 2h"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Clock),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.set_provider_cooldown_ui(&pid_cd2h, "2h", cx);
                            }),
                        ))
                        .when(
                            on_cd || qstate.level == QuotaHealthLevel::Exhausted,
                            |row| {
                                row.child(button(
                                    "prov-btn-clear-cd",
                                    p,
                                    loc.tr("解除冷却", "Clear Cooldown"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Small,
                                    Some(IconName::Refresh),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.clear_target_cooldown_ui(&pid_clear, cx);
                                    }),
                                ))
                            },
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .px(ui_length(11.0))
                        .py(ui_length(8.0))
                        .rounded(ui_length(8.0))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(ui_length(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family("monospace")
                                .text_size(ui_length(11.3))
                                .text_color(p.muted.to_hsla())
                                .truncate()
                                .child(cli_report_cmd),
                        )
                        .child(button(
                            "prov-copy-cli-cmd",
                            p,
                            loc.tr("复制上报命令", "Copy CLI"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Copy),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(cli_copy.clone()));
                                this.show_toast_toned(
                                    loc.tr(
                                        "已复制 CLI 额度上报命令",
                                        "Copied CLI quota report command",
                                    ),
                                    ToastTone::Info,
                                    cx,
                                );
                            }),
                        )),
                ),
        );

        // Card 2: Models Roster & Per-Model Cooldowns
        let mut model_rows: Vec<AnyElement> = Vec::new();
        for (mid, mcfg) in &self.config.models {
            if mcfg.provider != provider_id {
                continue;
            }
            let model_cd = self
                .runtime
                .quota_ledger
                .models
                .get(mid)
                .filter(|m| m.is_on_cooldown(now));
            let cd_rem = model_cd
                .and_then(|m| m.cooldown_until)
                .and_then(|u| format_countdown(u, now));
            let roles_str = if mcfg.roles.is_empty() {
                "general".to_string()
            } else {
                mcfg.roles.join(" · ")
            };
            let mid_cd = mid.clone();
            let mid_minus = mid.clone();
            let mid_plus = mid.clone();
            let mid_edit = mid.clone();
            let mid_del = mid.clone();
            let pid_for_edit = provider_id.to_string();

            model_rows.push(
                div()
                    .w_full()
                    .px(ui_length(12.0))
                    .py(ui_length(10.0))
                    .rounded(ui_length(9.0))
                    .bg(p.panel)
                    .border_1()
                    .border_color(if model_cd.is_some() {
                        p.warning.alpha(0.55).to_hsla()
                    } else {
                        p.border_subtle.to_hsla()
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(10.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(ui_length(3.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .child(
                                        div()
                                            .font_family("monospace")
                                            .text_size(ui_length(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text.to_hsla())
                                            .child(mid.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(ui_length(6.0))
                                            .py(ui_length(1.5))
                                            .rounded(ui_length(4.5))
                                            .bg(p.secondary)
                                            .text_size(ui_length(10.5))
                                            .text_color(p.accent.to_hsla())
                                            .child(roles_str),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(11.3))
                                    .text_color(p.muted.to_hsla())
                                    .child(match (&cd_rem, loc) {
                                        (Some(r), UiLocale::ZhCn) => {
                                            format!(
                                                "❄ 单模型冷却剩 {r} · 基准权重 {}",
                                                mcfg.priority
                                            )
                                        }
                                        (Some(r), UiLocale::EnUs) => {
                                            format!(
                                                "❄ Model cooldown {r} · Priority {}",
                                                mcfg.priority
                                            )
                                        }
                                        (None, UiLocale::ZhCn) => {
                                            format!(
                                                "{} · 基准权重 {}",
                                                mcfg.label(mid),
                                                mcfg.priority
                                            )
                                        }
                                        (None, UiLocale::EnUs) => {
                                            format!(
                                                "{} · Base priority {}",
                                                mcfg.label(mid),
                                                mcfg.priority
                                            )
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(ui_length(5.0))
                            .child(button(
                                SharedString::from(format!("model-prio-dec-{mid}")),
                                p,
                                "-5",
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                None,
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.adjust_model_priority_ui(&mid_minus, -5, cx);
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("model-prio-inc-{mid}")),
                                p,
                                "+5",
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                None,
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.adjust_model_priority_ui(&mid_plus, 5, cx);
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("model-cd-toggle-{mid}")),
                                p,
                                if model_cd.is_some() {
                                    loc.tr("解除冷却", "Unfreeze")
                                } else {
                                    loc.tr("429 冷却", "429 Cooldown")
                                },
                                if model_cd.is_some() {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Outline
                                },
                                ButtonSize::Small,
                                Some(IconName::Clock),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.toggle_model_cooldown_ui(&mid_cd, cx);
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("model-edit-{mid}")),
                                p,
                                loc.tr("编辑", "Edit"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Edit),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.open_model_editor(
                                        pid_for_edit.clone(),
                                        Some(mid_edit.clone()),
                                        cx,
                                    );
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("model-del-{mid}")),
                                p,
                                "",
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Trash),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.remove_model_ui(&mid_del, cx);
                                }),
                            )),
                    )
                    .into_any_element(),
            );
        }

        let models_card = surface_card(
            p,
            14.0,
            p.border_subtle,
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
                        .gap(ui_length(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_length(8.0))
                                .child(svg_icon(IconName::Layers, 15.0, p.accent))
                                .child(
                                    div()
                                        .text_size(ui_length(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text.to_hsla())
                                        .child(loc.tr(
                                            "关联模型与独立限流冷却",
                                            "Bound Models & Per-Model Cooldowns",
                                        )),
                                ),
                        )
                        .child(button(
                            "prov-add-model-btn",
                            p,
                            loc.tr("添加模型", "Add Model"),
                            ButtonVariant::Primary,
                            ButtonSize::Small,
                            Some(IconName::Plus),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.open_model_editor(pid_add_model.clone(), None, cx);
                            }),
                        )),
                )
                .child(if model_rows.is_empty() {
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.subtle_text.to_hsla())
                        .child(loc.tr(
                            "尚未登记关联模型。点击右上角「添加模型」为此供应商绑定模型与角色权重。",
                            "No models bound yet. Click \"Add Model\" to register models and role priorities.",
                        ))
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(ui_length(8.0))
                        .children(model_rows)
                        .into_any_element()
                }),
        );

        // Card 3: Bound CLI Agents Matrix
        let cli_candidates = [
            ManagedAgentId::Omp,
            ManagedAgentId::Codex,
            ManagedAgentId::Antigravity,
            ManagedAgentId::ClaudeCode,
            ManagedAgentId::OpenCode,
            ManagedAgentId::GeminiCli,
            ManagedAgentId::KimiCli,
            ManagedAgentId::Pi,
            ManagedAgentId::QwenCode,
            ManagedAgentId::KiroCli,
            ManagedAgentId::Goose,
        ];
        let mut agent_tiles: Vec<AnyElement> = Vec::new();
        for cli_agent in cli_candidates {
            let is_bound = pcfg.bound_agents.contains(&cli_agent);
            let is_installed = self
                .runtime
                .agent_inventory
                .get(cli_agent)
                .is_some_and(|i| i.presence == AgentPresence::Installed);
            let sub = if is_installed {
                loc.tr("本机已安装就绪", "Installed & ready").to_string()
            } else {
                loc.tr("本机未检出可执行文件", "Not installed on this machine")
                    .to_string()
            };
            let pid_toggle = provider_id.to_string();
            agent_tiles.push(
                ergonomic_switch_tile(
                    p,
                    SharedString::from(format!("prov-agent-{provider_id}-{}", cli_agent.as_str())),
                    is_bound,
                    false,
                    cli_agent.display_name().to_string(),
                    sub,
                    None,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_provider_bound_agent_ui(&pid_toggle, cli_agent, !is_bound, cx);
                    }),
                )
                .into_any_element(),
            );
        }

        let bound_agents_card = surface_card(
            p,
            14.0,
            p.border_subtle,
            div()
                .w_full()
                .p(ui_length(18.0))
                .flex()
                .flex_col()
                .gap(ui_length(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_length(8.0))
                        .child(svg_icon(IconName::Terminal, 15.0, p.accent))
                        .child(
                            div()
                                .text_size(ui_length(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text.to_hsla())
                                .child(loc.tr(
                                    "可用调用客户端绑定（联动本机安装检测）",
                                    "Bound CLI Agents (Host-Install Aware)",
                                )),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .grid()
                        .grid_cols(layout.matrix_columns() as u16)
                        .gap(ui_length(10.0))
                        .children(agent_tiles),
                ),
        );

        div()
            .w_full()
            .py(ui_length(22.0))
            .px(ui_length(layout.detail_padding()))
            .flex()
            .flex_col()
            .gap(ui_length(16.0))
            .child(quota_card)
            .child(models_card)
            .child(bound_agents_card)
    }
}
