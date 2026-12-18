//! Auto-Configure / Sync All dry-run diff preview modal (`ActiveModal::SyncPreview`) and
//! in-context Skill Directories manager modal (`ActiveModal::SkillSources`).

use std::collections::BTreeMap;

use gpui::{
    AnyElement, Context, Corners, FontWeight, PathPromptOptions, Pixels, SharedString, div,
    prelude::*, px,
};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, ToggleBadgeTone, button, button_with_spinner, modal_overlay,
        segmented_pill_group, segmented_pill_item_sized, status_dot, toggle_option_card,
    },
    icons::svg_icon,
    ui_length,
};

use crate::{
    core::{
        model::{
            AgentId, AutoConfigAssetKind, AutoConfigConflict, ConflictStrategy, PlannedAction,
            PlannedActionKind, SkillSourceDirKind,
        },
        skill_catalog::{SkillDirectoryEntry, SkillDirectoryOrigin},
    },
    gui::{
        state::{ActiveModal, ToastTone, UiLocale},
        views::PreenAppView,
    },
};

impl PreenAppView {
    pub(super) fn render_sync_preview_modal(
        &self,
        p: &ThemePalette,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let opts = &self.runtime.auto_config_options;
        let plan = self.runtime.auto_config_plan.as_ref();
        let applying = self.runtime.syncing_background;

        let mode_pills = vec![
            segmented_pill_item_sized(
                p,
                "sync-mode-quick",
                loc.tr("安全同步（导入 + 修复）", "Quick Sync (Import & Repair)"),
                Some(IconName::ShieldCheck),
                !opts.sync_to_detected_agents,
                None,
                true,
                10.0,
                5.0,
                12.0,
                cx.listener(|this, _, _, cx| {
                    this.runtime.auto_config_options.sync_to_detected_agents = false;
                    this.recompute_auto_config_plan(cx);
                }),
            ),
            segmented_pill_item_sized(
                p,
                "sync-mode-distribute",
                loc.tr("分发到全部已检出客户端", "Distribute to All Detected"),
                Some(IconName::Flow),
                opts.sync_to_detected_agents,
                None,
                true,
                10.0,
                5.0,
                12.0,
                cx.listener(|this, _, _, cx| {
                    this.runtime.auto_config_options.sync_to_detected_agents = true;
                    this.recompute_auto_config_plan(cx);
                }),
            ),
        ];

        let strategies: [(ConflictStrategy, &'static str, &'static str); 4] = [
            (ConflictStrategy::Skip, "跳过冲突", "Skip"),
            (ConflictStrategy::RenameWithSuffix, "自动重命名", "Rename"),
            (ConflictStrategy::PreferPreen, "保留 Preen", "Keep Preen"),
            (ConflictStrategy::PreferAgent, "采用宿主", "Keep Host"),
        ];
        let active_strat_idx = strategies
            .iter()
            .position(|(s, _, _)| *s == opts.conflict_strategy)
            .unwrap_or(0);
        let strategy_pills: Vec<AnyElement> = strategies
            .into_iter()
            .enumerate()
            .map(|(idx, (strat, zh, en))| {
                segmented_pill_item_sized(
                    p,
                    ("sync-conflict-strat", idx),
                    loc.tr(zh, en),
                    None,
                    opts.conflict_strategy == strat,
                    None,
                    true,
                    8.0,
                    4.0,
                    11.5,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.auto_config_options.conflict_strategy = strat;
                        this.recompute_auto_config_plan(cx);
                    }),
                )
            })
            .collect();

        // Group planned actions by Universal (~/.agents/skills) + Agent for clean visual scanning
        let mut universal_actions: Vec<&PlannedAction> = Vec::new();
        let mut grouped: BTreeMap<AgentId, Vec<&PlannedAction>> = BTreeMap::new();
        let mut total_actions = 0usize;
        let mut conflict_count = 0usize;
        let mut warning_count = 0usize;
        if let Some(pl) = plan {
            total_actions = pl.actions.len();
            conflict_count = pl.conflicts.len();
            warning_count = pl.warnings.len();
            for act in &pl.actions {
                if act.universal_target {
                    universal_actions.push(act);
                } else {
                    grouped.entry(act.agent).or_default().push(act);
                }
            }
        }

        let mut plan_groups: Vec<(SharedString, Vec<&PlannedAction>)> = Vec::new();
        if !universal_actions.is_empty() {
            plan_groups.push((
                loc.tr(
                    "通用标准目录 (~/.agents/skills)",
                    "Universal (~/.agents/skills)",
                )
                .into(),
                universal_actions,
            ));
        }
        for (agent, actions) in grouped {
            plan_groups.push((agent.display_name().into(), actions));
        }

        let mut plan_rows: Vec<AnyElement> = Vec::new();
        for (group_title, actions) in plan_groups {
            let mut action_els: Vec<AnyElement> = Vec::new();
            for act in actions {
                let (badge_c, tag_txt) = match act.kind {
                    PlannedActionKind::ImportSkill => {
                        (p.accent, loc.tr("+ 导入 Skill", "+ Import Skill"))
                    }
                    PlannedActionKind::ImportMcp => {
                        (p.accent, loc.tr("+ 导入 MCP", "+ Import MCP"))
                    }
                    PlannedActionKind::AttachSkillAgent | PlannedActionKind::MountSkill => {
                        (p.success_bright, loc.tr("+ 挂载 Skill", "+ Mount Skill"))
                    }
                    PlannedActionKind::AttachMcpAgent | PlannedActionKind::UpsertMcp => {
                        (p.success_bright, loc.tr("~ 写入 MCP", "~ Write MCP"))
                    }
                    PlannedActionKind::RepairSkillMount | PlannedActionKind::RepairMcp => {
                        (p.warning, loc.tr("⚡ 修复偏移", "Repair Drift"))
                    }
                };
                action_els.push(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(ui_length(3.0))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap(ui_length(8.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .px(ui_length(6.5))
                                        .py(ui_length(1.5))
                                        .rounded(ui_length(4.5))
                                        .bg(badge_c.alpha(0.14))
                                        .text_size(ui_length(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(badge_c.to_hsla())
                                        .child(tag_txt),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(ui_length(12.2))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text.to_hsla())
                                        .truncate()
                                        .child(act.id.clone()),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(ui_length(11.2))
                                .line_height(ui_length(16.0))
                                .text_color(p.subtle_text.to_hsla())
                                .child(localize_planned_action_detail(act, loc)),
                        )
                        .into_any_element(),
                );
            }

            plan_rows.push(
                div()
                    .w_full()
                    .p(ui_length(11.0))
                    .rounded(ui_length(10.0))
                    .bg(p.console_bg)
                    .border_1()
                    .border_color(p.border_subtle.to_hsla())
                    .flex()
                    .flex_col()
                    .gap(ui_length(7.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(ui_length(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text.to_hsla())
                                    .child(group_title),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(11.0))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child(match loc {
                                        UiLocale::ZhCn => format!("{} 项变更", action_els.len()),
                                        UiLocale::EnUs => {
                                            if action_els.len() == 1 {
                                                "1 change".to_string()
                                            } else {
                                                format!("{} changes", action_els.len())
                                            }
                                        }
                                    }),
                            ),
                    )
                    .children(action_els)
                    .into_any_element(),
            );
        }

        if let Some(pl) = plan
            && !pl.conflicts.is_empty()
        {
            let mut conflict_els: Vec<AnyElement> = Vec::new();
            for c in &pl.conflicts {
                conflict_els.push(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(ui_length(2.5))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_length(6.0))
                                .child(status_dot(p.warning, None, false))
                                .child(
                                    div()
                                        .text_size(ui_length(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text.to_hsla())
                                        .child(format!(
                                            "{} ({})",
                                            c.id,
                                            if c.universal_target {
                                                loc.tr("通用目录", "Universal")
                                            } else {
                                                c.agent.display_name()
                                            }
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(ui_length(11.0))
                                .line_height(ui_length(16.0))
                                .text_color(p.muted.to_hsla())
                                .child(localize_conflict_reason(c, loc)),
                        )
                        .into_any_element(),
                );
            }
            plan_rows.push(
                div()
                    .w_full()
                    .p(ui_length(11.0))
                    .rounded(ui_length(10.0))
                    .bg(p.warning.alpha(0.08))
                    .border_1()
                    .border_color(p.warning.alpha(0.32).to_hsla())
                    .flex()
                    .flex_col()
                    .gap(ui_length(7.0))
                    .child(
                        div()
                            .text_size(ui_length(12.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.warning.to_hsla())
                            .child(match loc {
                                UiLocale::ZhCn => {
                                    format!(
                                        "发现 {conflict_count} 项定义冲突（将按上方冲突策略处理）"
                                    )
                                }
                                UiLocale::EnUs => {
                                    if conflict_count == 1 {
                                        "1 definition conflict (handled by policy above)".to_string()
                                    } else {
                                        format!(
                                            "{conflict_count} definition conflicts (handled by policy above)"
                                        )
                                    }
                                }
                            }),
                    )
                    .children(conflict_els)
                    .into_any_element(),
            );
        }

        if let Some(pl) = plan
            && !pl.warnings.is_empty()
        {
            let warn_els: Vec<AnyElement> = pl
                .warnings
                .iter()
                .map(|w| {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(ui_length(11.2))
                        .line_height(ui_length(16.0))
                        .text_color(p.muted.to_hsla())
                        .child(localize_plan_warning(w, loc))
                        .into_any_element()
                })
                .collect();
            plan_rows.push(
                div()
                    .w_full()
                    .p(ui_length(11.0))
                    .rounded(ui_length(10.0))
                    .bg(p.warning.alpha(0.08))
                    .border_1()
                    .border_color(p.warning.alpha(0.32).to_hsla())
                    .flex()
                    .flex_col()
                    .gap(ui_length(6.0))
                    .child(
                        div()
                            .text_size(ui_length(12.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.warning.to_hsla())
                            .child(match loc {
                                UiLocale::ZhCn => {
                                    format!("需人工确认的提示项（{warning_count}）")
                                }
                                UiLocale::EnUs => {
                                    if warning_count == 1 {
                                        "1 item needing manual review".to_string()
                                    } else {
                                        format!("{warning_count} items needing manual review")
                                    }
                                }
                            }),
                    )
                    .children(warn_els)
                    .into_any_element(),
            );
        }

        let backup_note = match loc {
            UiLocale::ZhCn => format!(
                "安全保障：写入前自动创建滚动快照（保留最近 {} 份），随时可在设置中一键回滚。",
                self.config.settings.backup_retention
            ),
            UiLocale::EnUs => format!(
                "Safety: automatic pre-write backups enabled (retaining {} snapshots) with 1-click rollback in Settings.",
                self.config.settings.backup_retention
            ),
        };

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(segmented_pill_group(
                p,
                "sync-preview-mode-group",
                usize::from(opts.sync_to_detected_agents),
                true,
                mode_pills,
            ))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(ui_length(5.0))
                    .child(
                        div()
                            .text_size(ui_length(11.5))
                            .text_color(p.muted.to_hsla())
                            .child(loc.tr("同名定义冲突策略", "Conflict Resolution Policy")),
                    )
                    .child(segmented_pill_group(
                        p,
                        "sync-preview-strategy-group",
                        active_strat_idx,
                        true,
                        strategy_pills,
                    )),
            )
            .child(
                div()
                    .id("sync-preview-plan-scroll")
                    .w_full()
                    .max_h(ui_length(300.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(ui_length(8.0))
                    .child(if plan_rows.is_empty() {
                        div()
                            .w_full()
                            .py(ui_length(24.0))
                            .px(ui_length(14.0))
                            .rounded(ui_length(10.0))
                            .bg(p.console_bg)
                            .border_1()
                            .border_color(p.border_subtle.to_hsla())
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(ui_length(8.0))
                            .child(status_dot(p.success_bright, None, false))
                            .child(
                                div()
                                    .text_size(ui_length(12.5))
                                    .text_color(p.muted.to_hsla())
                                    .child(loc.tr(
                                        "当前所有已检出客户端均已完全同步，无需写入变更。",
                                        "All detected clients are already in sync — no changes needed.",
                                    )),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(ui_length(8.0))
                            .children(plan_rows)
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .w_full()
                    .px(ui_length(10.0))
                    .py(ui_length(8.0))
                    .rounded(ui_length(8.0))
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.border_subtle.to_hsla())
                    .flex()
                    .items_center()
                    .gap(ui_length(8.0))
                    .child(
                        div()
                            .flex_none()
                            .child(svg_icon(IconName::ShieldCheck, 14.0, p.success_bright)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_length(11.3))
                            .line_height(ui_length(16.0))
                            .text_color(p.muted.to_hsla())
                            .child(backup_note),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .pt(ui_length(4.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(ui_length(10.0))
                    .child(
                        div()
                            .text_size(ui_length(11.5))
                            .text_color(p.subtle_text.to_hsla())
                            .child(match loc {
                                UiLocale::ZhCn => {
                                    format!(
                                        "共 {total_actions} 项计划操作 · {conflict_count} 项冲突"
                                    )
                                }
                                UiLocale::EnUs => {
                                    let act_word = if total_actions == 1 {
                                        "planned action"
                                    } else {
                                        "planned actions"
                                    };
                                    let conf_word = if conflict_count == 1 {
                                        "conflict"
                                    } else {
                                        "conflicts"
                                    };
                                    format!(
                                        "{total_actions} {act_word} · {conflict_count} {conf_word}"
                                    )
                                }
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(button(
                                "sync-preview-cancel",
                                p,
                                loc.tr("取消", "Cancel"),
                                ButtonVariant::Outline,
                                ButtonSize::Normal,
                                None,
                                false,
                                applying,
                                None,
                                cx.listener(|this, _, window, cx| {
                                    this.close_modal(window, cx);
                                }),
                            ))
                            .child(button_with_spinner(
                                "sync-preview-apply",
                                p,
                                if applying {
                                    loc.tr("正在应用…", "Applying…")
                                } else {
                                    loc.tr("确认并应用", "Apply All")
                                },
                                ButtonVariant::Primary,
                                ButtonSize::Normal,
                                Some(IconName::Check),
                                applying,
                                false,
                                applying || (total_actions == 0 && conflict_count == 0),
                                None,
                                cx.listener(|this, _, window, cx| {
                                    this.apply_auto_config_plan(window, cx);
                                }),
                            )),
                    ),
            );

        modal_overlay(
            p,
            "modal-sync-preview",
            loc.tr("自动配置与同步预览", "Auto-Configure & Sync Preview"),
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                if !this.runtime.syncing_background {
                    this.close_modal(window, cx);
                }
            }),
        )
        .into_any_element()
    }

    pub(super) fn open_skill_sources_modal(&mut self, cx: &mut Context<Self>) {
        self.skill_source_path_input
            .update(cx, |inp, cx| inp.clear(cx));
        self.runtime.modal_error = None;
        self.active_modal = Some(ActiveModal::SkillSources);
        cx.notify();
    }

    pub(super) fn render_skill_sources_modal(
        &self,
        p: &ThemePalette,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let body = div()
            .id("skill-sources-modal-scroll")
            .w_full()
            .max_h(ui_length(470.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(ui_length(14.0))
            .child(self.render_skill_sources_editor_section(p, "modal", cx));

        modal_overlay(
            p,
            "modal-skill-sources",
            loc.tr("技能目录与来源管理", "Skill Directories & Sources"),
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

    /// Reusable Skill Directories & Custom Sources panel shared between the in-context
    /// `ActiveModal::SkillSources` drawer and `SettingsCategory::SkillSourcesAndMount`.
    pub(super) fn render_skill_sources_editor_section(
        &self,
        p: &ThemePalette,
        id_prefix: &'static str,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let snap = &self.runtime.skill_catalog_snapshot;

        // Count skills discovered per canonical/raw directory path from snapshot locations
        let count_for_dir = |entry: &SkillDirectoryEntry| -> usize {
            snap.skills
                .iter()
                .filter(|s| {
                    s.locations
                        .iter()
                        .any(|loc_item| loc_item.path.starts_with(&entry.path))
                })
                .count()
        };

        // 1. Standard / Universal & Detected Agent Built-in Directories
        let builtin_rows: Vec<AnyElement> = snap
            .directories
            .iter()
            .filter(|d| {
                matches!(
                    d.origin,
                    SkillDirectoryOrigin::UniversalGlobal
                        | SkillDirectoryOrigin::AgentGlobal { .. }
                        | SkillDirectoryOrigin::BuiltinExternalAgent { .. }
                ) && (d.exists || matches!(d.origin, SkillDirectoryOrigin::UniversalGlobal))
            })
            .enumerate()
            .map(|(idx, dir_entry)| {
                let cnt = count_for_dir(dir_entry);
                let path_for_open = dir_entry.path.clone();
                let short_path = self.paths.shorten_home(&dir_entry.path);
                let is_universal =
                    matches!(dir_entry.origin, SkillDirectoryOrigin::UniversalGlobal);

                div()
                    .w_full()
                    .px(ui_length(11.0))
                    .py(ui_length(8.5))
                    .rounded(ui_length(9.0))
                    .bg(p.console_bg)
                    .border_1()
                    .border_color(if is_universal {
                        p.accent.alpha(0.32).to_hsla()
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
                            .gap(ui_length(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(6.0))
                                    .child(status_dot(
                                        if dir_entry.exists {
                                            p.success_bright
                                        } else {
                                            p.subtle_text
                                        },
                                        None,
                                        false,
                                    ))
                                    .child(
                                        div()
                                            .text_size(ui_length(12.2))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text.to_hsla())
                                            .truncate()
                                            .child(dir_entry.label.clone()),
                                    )
                                    .when(is_universal, |r| {
                                        r.child(
                                            div()
                                                .px(ui_length(6.0))
                                                .py(ui_length(1.0))
                                                .rounded(ui_length(4.5))
                                                .bg(p.accent.alpha(0.14))
                                                .text_size(ui_length(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.accent.to_hsla())
                                                .child(loc.tr("通用标准", "Universal")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(ui_length(11.0))
                                    .text_color(p.subtle_text.to_hsla())
                                    .truncate()
                                    .child(short_path),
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
                                    .px(ui_length(6.5))
                                    .py(ui_length(1.5))
                                    .rounded(ui_length(5.0))
                                    .bg(p.secondary)
                                    .text_size(ui_length(10.8))
                                    .text_color(p.muted.to_hsla())
                                    .child(format!("{cnt}")),
                            )
                            .when(dir_entry.exists, |r| {
                                r.child(button(
                                    SharedString::from(format!(
                                        "{id_prefix}-open-builtin-dir-{idx}"
                                    )),
                                    p,
                                    loc.tr("打开", "Open"),
                                    ButtonVariant::Ghost,
                                    ButtonSize::Small,
                                    Some(IconName::FolderOpen),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_path_in_system(&path_for_open, cx);
                                    }),
                                ))
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        // 2. Custom User Skill Directories
        let custom_rows: Vec<AnyElement> = self
            .config
            .skill_sources
            .iter()
            .map(|src| {
                let src_id_toggle = src.id.clone();
                let src_id_del = src.id.clone();
                let is_enabled = src.enabled;
                let expanded = crate::platform::expand_tilde(&src.path, &self.paths.home_dir);
                let short_p = self.paths.shorten_home(&expanded);
                let rec_badge = if src.recursive {
                    loc.tr("递归扫描", "Recursive")
                } else {
                    loc.tr("单层目录", "Flat")
                };

                div()
                    .w_full()
                    .px(ui_length(11.0))
                    .py(ui_length(9.0))
                    .rounded(ui_length(9.0))
                    .bg(p.surface)
                    .border_1()
                    .border_color(if is_enabled {
                        p.border.to_hsla()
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
                            .gap(ui_length(2.5))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(6.0))
                                    .child(status_dot(
                                        if is_enabled { p.accent } else { p.subtle_text },
                                        None,
                                        false,
                                    ))
                                    .child(
                                        div()
                                            .text_size(ui_length(12.2))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if is_enabled {
                                                p.text.to_hsla()
                                            } else {
                                                p.muted.to_hsla()
                                            })
                                            .truncate()
                                            .child(src.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(ui_length(6.0))
                                            .py(ui_length(1.0))
                                            .rounded(ui_length(4.5))
                                            .bg(p.secondary)
                                            .text_size(ui_length(10.0))
                                            .text_color(p.subtle_text.to_hsla())
                                            .child(rec_badge),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(ui_length(11.0))
                                    .text_color(p.subtle_text.to_hsla())
                                    .truncate()
                                    .child(short_p),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(ui_length(6.0))
                            .child(button(
                                SharedString::from(format!("{id_prefix}-toggle-src-{}", src.id)),
                                p,
                                if is_enabled {
                                    loc.tr("停用", "Disable")
                                } else {
                                    loc.tr("启用", "Enable")
                                },
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                None,
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.toggle_custom_skill_source(
                                        &src_id_toggle,
                                        !is_enabled,
                                        cx,
                                    );
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("{id_prefix}-del-src-{}", src.id)),
                                p,
                                loc.tr("移除", "Remove"),
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Trash),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.remove_custom_skill_source_ui(&src_id_del, cx);
                                }),
                            )),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            // Add custom skill directory bar
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(ui_length(8.0))
                    .child(
                        div()
                            .text_size(ui_length(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text.to_hsla())
                            .child(loc.tr("自定义技能文件夹", "Custom Skill Folders")),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(self.skill_source_path_input.clone()),
                            )
                            .child(button(
                                SharedString::from(format!("{id_prefix}-browse-skill-source")),
                                p,
                                loc.tr("浏览…", "Browse…"),
                                ButtonVariant::Outline,
                                ButtonSize::Normal,
                                Some(IconName::Folder),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    let title = this.ui_prefs.locale.tr(
                                        "选择技能仓库目录或工作区目录",
                                        "Select Skill Folder or Workspace",
                                    );
                                    let rx = cx.prompt_for_paths(PathPromptOptions {
                                        files: false,
                                        directories: true,
                                        multiple: false,
                                        prompt: Some(title.into()),
                                    });
                                    cx.spawn(async move |view, cx| {
                                        if let Ok(Ok(Some(mut paths))) = rx.await
                                            && let Some(chosen) = paths.pop()
                                        {
                                            let _ = view.update(cx, |this, cx| {
                                                let s = chosen.display().to_string();
                                                this.skill_source_path_input
                                                    .update(cx, |inp, cx| inp.set_text(&s, cx));
                                                this.runtime.modal_error = None;
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                }),
                            ))
                            .child(button(
                                SharedString::from(format!("{id_prefix}-add-skill-source")),
                                p,
                                loc.tr("添加目录", "Add Folder"),
                                ButtonVariant::Primary,
                                ButtonSize::Normal,
                                Some(IconName::FolderPlus),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.submit_add_custom_skill_source(cx);
                                }),
                            )),
                    )
                    .child(toggle_option_card(
                        p,
                        SharedString::from(format!("{id_prefix}-skill-source-recursive")),
                        self.runtime.skill_source_recursive,
                        loc.tr("递归扫描子目录中的 SKILL.md", "Recursively scan nested SKILL.md folders"),
                        Some((
                            loc.tr("深度 ≤ 3", "Depth ≤ 3").into(),
                            ToggleBadgeTone::Accent,
                        )),
                        loc.tr(
                            "开启后自动发现分类技能包或项目工作区内的嵌套技能（自动跳过 .git / node_modules / target）。",
                            "Automatically discover nested skill packs while skipping .git, node_modules, and target.",
                        ),
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.runtime.skill_source_recursive = !this.runtime.skill_source_recursive;
                            cx.notify();
                        }),
                    ))
                    .when_some(self.runtime.modal_error.clone(), |col, err| {
                        col.child(
                            div()
                                .text_size(ui_length(12.0))
                                .text_color(p.danger.to_hsla())
                                .child(err),
                        )
                    }),
            )
            .child(if custom_rows.is_empty() {
                div()
                    .text_size(ui_length(11.8))
                    .text_color(p.subtle_text.to_hsla())
                    .child(loc.tr(
                        "尚未添加自定义技能目录，可添加本地共享技能包或 Git 克隆目录。",
                        "No custom skill directories configured yet. Add a local skill pack or shared folder above.",
                    ))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(ui_length(6.0))
                    .children(custom_rows)
                    .into_any_element()
            })
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(ui_length(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text.to_hsla())
                            .child(loc.tr(
                                "已检测到的主流标准与客户端目录",
                                "Detected Standard & Client Skill Directories",
                            )),
                    )
                    .child(
                        div()
                            .text_size(ui_length(11.2))
                            .text_color(p.subtle_text.to_hsla())
                            .child(format!("{} {}", builtin_rows.len(), loc.tr("个目录", "dirs"))),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(ui_length(6.0))
                    .children(builtin_rows),
            )
    }

    pub(super) fn submit_add_custom_skill_source(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let raw = self.skill_source_path_input.read(cx).text();
        if raw.trim().is_empty() {
            self.runtime.modal_error = Some(
                loc.tr(
                    "请输入或选择要添加的技能目录路径",
                    "Please enter or browse a folder path",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let recursive = self.runtime.skill_source_recursive;
        match self.config.add_skill_source(
            &self.paths,
            raw.trim(),
            None,
            SkillSourceDirKind::Directory,
            recursive,
            3,
        ) {
            Ok(added) => {
                let _ = self.config.save(&self.paths);
                self.skill_source_path_input
                    .update(cx, |inp, cx| inp.clear(cx));
                self.runtime.modal_error = None;
                self.rebuild_local_caches();
                let msg = match loc {
                    UiLocale::ZhCn => format!("已添加技能目录 `{}`", added.label),
                    UiLocale::EnUs => format!("Added skill directory `{}`", added.label),
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(err) => {
                self.runtime.modal_error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub(super) fn toggle_custom_skill_source(
        &mut self,
        source_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self
            .config
            .set_skill_source_enabled(source_id, enabled)
            .is_ok()
        {
            let _ = self.config.save(&self.paths);
            self.rebuild_local_caches();
            cx.notify();
        }
    }

    pub(super) fn remove_custom_skill_source_ui(
        &mut self,
        source_id: &str,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        if let Ok(removed) = self.config.remove_skill_source(source_id) {
            let _ = self.config.save(&self.paths);
            self.rebuild_local_caches();
            let msg = match loc {
                UiLocale::ZhCn => format!("已移除自定义技能目录 `{}`", removed.label),
                UiLocale::EnUs => format!("Removed custom skill directory `{}`", removed.label),
            };
            self.show_toast_toned(msg, ToastTone::Info, cx);
        }
    }
}

/// Localizes core dry-run `PlannedAction.detail` strings for `UiLocale::EnUs` without leaking
/// Chinese core diagnostics, preserving exact Chinese details under `UiLocale::ZhCn`.
pub(super) fn localize_planned_action_detail(act: &PlannedAction, loc: UiLocale) -> String {
    if loc == UiLocale::ZhCn {
        return act.detail.clone();
    }
    let raw = act.detail.trim();
    let id = &act.id;
    let agent = act.agent.display_name();

    if let Some(rest) = raw.strip_prefix("冲突改名导入：") {
        return format!("Import renamed on conflict: {rest}");
    }
    if raw.starts_with("原位纳管外部软链技能") {
        return format!("Adopt external symlink skill `{id}` in place");
    }
    if raw.starts_with("备份并导入技能") {
        return format!("Back up and import skill `{id}` into the unified store");
    }
    if raw.starts_with("内容一致，关联至已纳管技能") {
        return format!("Identical content — link to managed skill `{id}`");
    }
    if raw.starts_with("内容一致，接管并统一为 Preen 托管挂载") {
        return format!("Identical content — adopt as Preen-managed mount for `{id}`");
    }
    if raw.starts_with("冲突以 Preen 版本为准") {
        return "Resolve conflict using Preen's version (backs up host folder first)".to_string();
    }
    if raw.contains("覆盖更新 Preen 技能仓库") {
        return format!("Resolve conflict by updating Preen store from {agent}");
    }
    if raw.starts_with("配置语义一致，关联至已纳管 MCP") {
        return format!("Matching definition — link to managed MCP `{id}`");
    }
    if raw.starts_with("冲突以 Preen 定义覆写宿主 MCP 配置") {
        return "Resolve conflict by overwriting host MCP config with Preen definition".to_string();
    }
    if raw.contains("更新 Preen MCP 配置") {
        return format!("Resolve conflict by updating Preen MCP config from {agent}");
    }
    if raw.starts_with("登记已禁用 MCP") {
        return format!("Register disabled MCP `{id}` (kept disabled)");
    }
    if let Some(start) = raw.find('（')
        && let Some(end) = raw.rfind('）')
        && raw.starts_with("导入 MCP ")
        && start < end
    {
        let endpoint = &raw[start + '（'.len_utf8()..end];
        return format!("Import MCP `{id}` ({endpoint})");
    }
    if raw.starts_with("修复技能漂移") {
        let status_label = if raw.contains("Missing") {
            "missing mount"
        } else if raw.contains("BrokenSymlink") {
            "broken symlink"
        } else if raw.contains("StaleCopy") {
            "stale copy"
        } else if raw.contains("Retargeted") {
            "retargeted symlink"
        } else if raw.contains("OrphanMount") {
            "orphan mount"
        } else {
            "mount drift"
        };
        return format!("Repair skill drift ({status_label}) for `{id}` on {agent}");
    }
    if raw.starts_with("补写缺失的托管 MCP 配置") {
        return format!("Write missing managed MCP `{id}` into {agent}");
    }
    if raw.starts_with("按 Preen 定义恢复被外部改动的 MCP 条目") {
        return format!("Restore externally modified MCP `{id}` from Preen definition");
    }
    if raw.starts_with("分发挂载技能") {
        return format!("Mount skill `{id}` onto {agent}");
    }
    if raw.starts_with("分发同步 MCP") {
        return format!("Distribute MCP `{id}` to {agent}");
    }

    match act.kind {
        PlannedActionKind::ImportSkill => format!("Import skill `{id}` from {agent}"),
        PlannedActionKind::ImportMcp => format!("Import MCP `{id}` from {agent}"),
        PlannedActionKind::AttachSkillAgent => format!("Attach managed skill `{id}` to {agent}"),
        PlannedActionKind::AttachMcpAgent => format!("Attach managed MCP `{id}` to {agent}"),
        PlannedActionKind::MountSkill => format!("Mount skill `{id}` onto {agent}"),
        PlannedActionKind::UpsertMcp => format!("Write MCP `{id}` to {agent}"),
        PlannedActionKind::RepairSkillMount => format!("Repair skill `{id}` mount on {agent}"),
        PlannedActionKind::RepairMcp => format!("Repair MCP `{id}` config in {agent}"),
    }
}

pub(super) fn localize_conflict_reason(conflict: &AutoConfigConflict, loc: UiLocale) -> String {
    if loc == UiLocale::ZhCn {
        return conflict.reason.clone();
    }
    let raw = conflict.reason.trim();
    if raw.contains("同名技能") || raw.contains("未托管技能") {
        return format!(
            "Skill `{}` has different content in {} than in Preen.",
            conflict.id,
            conflict.agent.display_name()
        );
    }
    if raw.contains("同名 MCP") {
        return format!(
            "MCP `{}` has different settings in {} ({}) than in Preen ({}).",
            conflict.id,
            conflict.agent.display_name(),
            conflict.incoming_summary,
            conflict.existing_summary
        );
    }
    if raw.contains("宿主 MCP 配置已被手动修改") {
        return format!(
            "Host MCP `{}` in {} was modified manually (preserved by default).",
            conflict.id,
            conflict.agent.display_name()
        );
    }
    match conflict.kind {
        AutoConfigAssetKind::Skill => format!(
            "Conflicting skill `{}` detected in {}.",
            conflict.id,
            conflict.agent.display_name()
        ),
        AutoConfigAssetKind::Mcp => format!(
            "Conflicting MCP `{}` detected in {}.",
            conflict.id,
            conflict.agent.display_name()
        ),
    }
}

pub(super) fn localize_plan_warning(raw: &str, loc: UiLocale) -> String {
    if loc == UiLocale::ZhCn {
        return raw.to_string();
    }
    let trimmed = raw.trim();
    if let Some((agent_part, err_part)) =
        trimmed.split_once(" 配置文件解析失败（已跳过写入以保护原文件）：")
    {
        return format!(
            "{agent_part} config failed to parse (skipped write to protect original): {err_part}"
        );
    }
    if trimmed.contains("中的非法技能目录名") {
        return "Skipped invalid skill folder name during scan.".to_string();
    }
    if trimmed.contains("中的非法 MCP 名称") {
        return "Skipped invalid MCP server name during scan.".to_string();
    }
    if trimmed.contains("在宿主侧被禁用，已保持原状") {
        return "Disabled host MCP entry was preserved as-is.".to_string();
    }
    if trimmed.contains("不支持旧版 SSE 协议") || trimmed.contains("传输协议，已跳过")
    {
        return "Skipped incompatible MCP transport for one or more clients.".to_string();
    }
    if trimmed
        .chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
    {
        "Some host entries were skipped for safety during planning.".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_preview_en_localization_has_zero_cjk_leaks() {
        let actions = [
            PlannedAction {
                kind: PlannedActionKind::ImportSkill,
                id: "code-review".into(),
                agent: AgentId::ClaudeCode,
                universal_target: false,
                detail: "备份并导入技能 `code-review` 至统一仓库".into(),
            },
            PlannedAction {
                kind: PlannedActionKind::ImportMcp,
                id: "filesystem-ext".into(),
                agent: AgentId::ClaudeCode,
                universal_target: false,
                detail:
                    "导入 MCP `filesystem-ext`（npx -y @modelcontextprotocol/server-filesystem）"
                        .into(),
            },
            PlannedAction {
                kind: PlannedActionKind::RepairSkillMount,
                id: "demo".into(),
                agent: AgentId::Cursor,
                universal_target: false,
                detail: "修复技能漂移（Missing）：目标缺失".into(),
            },
            PlannedAction {
                kind: PlannedActionKind::RepairSkillMount,
                id: "teamai".into(),
                agent: AgentId::Cursor,
                universal_target: false,
                detail: "内容一致，接管并统一为 Preen 托管挂载：`teamai`".into(),
            },
            PlannedAction {
                kind: PlannedActionKind::UpsertMcp,
                id: "context7".into(),
                agent: AgentId::Codex,
                universal_target: false,
                detail: "分发同步 MCP `context7` 至 Codex CLI".into(),
            },
        ];
        for act in &actions {
            let en = localize_planned_action_detail(act, UiLocale::EnUs);
            assert!(
                !en.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "unexpected CJK in EN action detail: `{en}`"
            );
            assert!(en.contains(&act.id));
        }

        let conflict = AutoConfigConflict {
            kind: AutoConfigAssetKind::Mcp,
            id: "context7".into(),
            agent: AgentId::Cursor,
            universal_target: false,
            existing_summary: "npx -y @upstash/context7-mcp".into(),
            incoming_summary: "npx -y custom-context7".into(),
            reason: "同名 MCP 服务在不同客户端下参数不一致".into(),
        };
        let en_reason = localize_conflict_reason(&conflict, UiLocale::EnUs);
        assert!(
            !en_reason
                .chars()
                .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
        );
        assert!(en_reason.contains("context7"));
        assert!(en_reason.contains("Cursor"));

        let skill_conflict = AutoConfigConflict {
            kind: AutoConfigAssetKind::Skill,
            id: "teamai".into(),
            agent: AgentId::Cursor,
            universal_target: false,
            existing_summary: "~/.local/share/preen/skills/teamai".into(),
            incoming_summary: "~/.cursor/skills/teamai".into(),
            reason: "宿主目录存在不同内容的未托管技能，默认跳过不覆盖".into(),
        };
        let en_skill_reason = localize_conflict_reason(&skill_conflict, UiLocale::EnUs);
        assert!(
            !en_skill_reason
                .chars()
                .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
        );
        assert!(en_skill_reason.contains("teamai"));

        let warn = localize_plan_warning(
            "Cursor 配置文件解析失败（已跳过写入以保护原文件）：unexpected EOF",
            UiLocale::EnUs,
        );
        assert!(!warn.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)));
        assert!(warn.contains("Cursor"));
        assert!(warn.contains("unexpected EOF"));
    }
}
