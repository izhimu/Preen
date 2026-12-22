//! View 2: Skills Studio — Zero-render-I/O cached catalog (`SkillCatalogSnapshot`), left `286px`
//! searchable 2-line list with source & client filters + Skill Directories trigger, and right
//! detail workbench featuring Universal `~/.agents/skills` switch, 1-click Apply to All Detected
//! / Disable All, Detected-first collapsible 16-client matrix, Adopt External Skill CTAs,
//! categorized package files (`scripts/`/`references/`/`assets/`), and expandable `SKILL.md`.

use std::collections::BTreeSet;

use gpui::{AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*, px};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, button, button_with_spinner, empty_state, ergonomic_switch_tile,
        segmented_pill_group, status_dot, surface_card,
    },
    icons::svg_icon,
    motion::{DURATION_FAST, animated_collapse, with_focus_visible},
    ui_length,
};

use crate::{
    core::{
        model::AgentId,
        skill_catalog::{CatalogSkillItem, SkillAttribution},
        skill_store::BUILTIN_PREEN_SKILL_ID,
        skill_sync::AdoptMode,
    },
    gui::{
        state::{ActiveModal, AgentFilter, SkillSourceFilter, ToastTone, UiLocale},
        views::{PreenAppView, centered_segmented_pill_item, ellipsize_single_line},
    },
};

impl PreenAppView {
    pub(super) fn filtered_catalog_skills(&self, cx: &Context<Self>) -> Vec<CatalogSkillItem> {
        let query = self
            .skill_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        let src_filter = self.runtime.skill_source_filter;
        let agent_filter = self.runtime.skill_agent_filter;
        let detected = self.detected_agent_set();

        self.runtime
            .skill_catalog_snapshot
            .skills
            .iter()
            .filter(|item| match src_filter {
                SkillSourceFilter::All => true,
                SkillSourceFilter::Managed => item.is_managed,
                SkillSourceFilter::External => !item.is_managed,
                SkillSourceFilter::Git => {
                    matches!(item.attribution, SkillAttribution::ManagedGit { .. })
                }
            })
            .filter(|item| {
                if !item.is_managed {
                    return matches!(agent_filter, AgentFilter::All | AgentFilter::DetectedOnly);
                }
                let mut effective_agents = item.agents.clone();
                effective_agents.extend(item.active_via_universal_agents.iter().copied());
                agent_filter.matches(&effective_agents, &detected)
            })
            .filter(|item| {
                if query.is_empty() {
                    return true;
                }
                item.id.to_ascii_lowercase().contains(&query)
                    || item.name.to_ascii_lowercase().contains(&query)
                    || item.summary.to_ascii_lowercase().contains(&query)
                    || item
                        .tags
                        .iter()
                        .any(|t| t.to_ascii_lowercase().contains(&query))
            })
            .cloned()
            .collect()
    }

    pub(super) fn render_skills_view(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let src_filter = self.runtime.skill_source_filter;
        let agent_filter = self.runtime.skill_agent_filter;
        let filtered = self.filtered_catalog_skills(cx);

        let active_item: Option<&CatalogSkillItem> = self
            .runtime
            .selected_skill
            .as_ref()
            .and_then(|sel| filtered.iter().find(|i| i.is_managed && &i.id == sel))
            .or_else(|| {
                self.runtime
                    .selected_external_skill
                    .as_ref()
                    .and_then(|sel| filtered.iter().find(|i| !i.is_managed && &i.id == sel))
            })
            .or_else(|| filtered.first());

        let detected_skill_agents: BTreeSet<AgentId> = self
            .detected_agent_set()
            .into_iter()
            .filter(|a| a.supports_skills())
            .collect();
        let total_skill_capable_cnt = AgentId::ALL
            .into_iter()
            .filter(|a| a.supports_skills())
            .count()
            .max(1);

        let source_pills: Vec<AnyElement> = SkillSourceFilter::ALL
            .into_iter()
            .map(|f| {
                centered_segmented_pill_item(
                    p,
                    ("skill-src-filter-pill", f.index()),
                    f.label_localized(loc),
                    src_filter == f,
                    4.0,
                    4.5,
                    11.2,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.skill_source_filter = f;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let list_rows: Vec<AnyElement> = filtered
            .iter()
            .map(|item| {
                let is_selected =
                    active_item.is_some_and(|a| a.id == item.id && a.is_managed == item.is_managed);
                self.render_skill_list_row(
                    p,
                    item,
                    is_selected,
                    &detected_skill_agents,
                    total_skill_capable_cnt,
                    cx,
                )
            })
            .collect();

        let total_source_dirs = self
            .runtime
            .skill_catalog_snapshot
            .directories
            .iter()
            .filter(|d| d.exists)
            .count()
            + self.config.skill_sources.len();

        let filter_btn_label = agent_filter.label_localized(loc);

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
                    .gap(ui_length(9.0))
                    .border_b_1()
                    .border_color(p.border_subtle.to_hsla())
                    .child(self.skill_search_input.clone())
                    .child(segmented_pill_group(
                        p,
                        "skills-source-filter-group",
                        src_filter.index(),
                        true,
                        source_pills,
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
                                        UiLocale::ZhCn => format!("{} 项结果", filtered.len()),
                                        UiLocale::EnUs => format!("{} items", filtered.len()),
                                    }),
                            )
                            .child(button(
                                "skill-cycle-agent-filter",
                                p,
                                filter_btn_label,
                                if agent_filter == AgentFilter::All {
                                    ButtonVariant::Ghost
                                } else {
                                    ButtonVariant::Outline
                                },
                                ButtonSize::Small,
                                Some(IconName::Sliders),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.cycle_skill_agent_filter(cx);
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .id("skills-left-list-scroll")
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
                            .child(if self.runtime.skill_catalog_snapshot.skills.is_empty() {
                                loc.tr(
                                    "暂无已纳管或外部发现的技能，可点击下方「技能目录」或右上角「导入 / 新建」。",
                                    "No managed or discovered skills yet. Open Skill Directories or click Add Skill.",
                                )
                            } else {
                                loc.tr("没有匹配当前筛选条件的技能。", "No skills match the active filters.")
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
                    .child(button(
                        "skills-rail-sources-btn",
                        p,
                        match loc {
                            UiLocale::ZhCn => format!("技能目录 ({total_source_dirs})"),
                            UiLocale::EnUs => format!("Skill Dirs ({total_source_dirs})"),
                        },
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Folders),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.open_skill_sources_modal(cx);
                        }),
                    ))
                    .child(
                        div()
                            .text_size(ui_length(10.8))
                            .text_color(p.subtle_text.to_hsla())
                            .child(match loc {
                                UiLocale::ZhCn => format!(
                                    "{} 外部",
                                    self.runtime.skill_catalog_snapshot.external_count
                                ),
                                UiLocale::EnUs => format!(
                                    "{} ext",
                                    self.runtime.skill_catalog_snapshot.external_count
                                ),
                            }),
                    ),
            );

        let right_detail = div()
            .id("skills-right-detail-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .py(ui_length(24.0))
            .px(ui_length(layout.detail_padding()))
            .child(match active_item {
                Some(item) => self.render_skill_detail_pane(layout, p, item, cx).into_any_element(),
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
                        IconName::FileText,
                        loc.tr("集中管理主流目录与 Git SKILL.md 技能包", "Manage Mainstream & Git SKILL.md Packages"),
                        loc.tr(
                            "支持自动扫描 ~/.agents/skills、16 款主流客户端与自定义文件夹，并一键挂载至全部已检出客户端。",
                            "Scan ~/.agents/skills, 16 AI clients, and custom folders — adopt or mount across detected clients in 1 click.",
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(button(
                                "skills-empty-add",
                                p,
                                loc.tr("导入 / 新建技能", "Add Skill"),
                                ButtonVariant::Primary,
                                ButtonSize::Small,
                                Some(IconName::Plus),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.open_skill_create_modal(cx);
                                }),
                            ))
                            .child(button(
                                "skills-empty-sources",
                                p,
                                loc.tr("配置技能目录", "Skill Directories"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Folders),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.open_skill_sources_modal(cx);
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

    fn render_skill_list_row(
        &self,
        p: &ThemePalette,
        item: &CatalogSkillItem,
        selected: bool,
        detected_skill_agents: &BTreeSet<AgentId>,
        total_skill_capable_cnt: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let skill_id = item.id.clone();
        let display_title = item.id.clone();
        let summary = ellipsize_single_line(&item.summary, 36);
        let is_managed = item.is_managed;
        let is_git = matches!(item.attribution, SkillAttribution::ManagedGit { .. });
        let mut effective_cnt_set = item.agents.clone();
        effective_cnt_set.extend(item.active_via_universal_agents.iter().copied());
        let (enabled_cnt, denom_cnt) = if !detected_skill_agents.is_empty() {
            (
                effective_cnt_set
                    .intersection(detected_skill_agents)
                    .count(),
                detected_skill_agents.len(),
            )
        } else {
            (effective_cnt_set.len(), total_skill_capable_cnt)
        };

        let sel_bg = p.selection;
        let hover_bg = p.hover;
        let accent = p.accent;
        let border_sel = p.accent.alpha(0.45);
        let text_c = p.text;
        let muted_c = p.muted;
        let sec_bg = p.secondary;
        let badge_text = if !is_managed {
            loc.tr("外部", "Ext").to_string()
        } else {
            format!("{enabled_cnt}/{denom_cnt}")
        };
        let badge_fg = if !is_managed {
            p.warning
        } else if enabled_cnt > 0 {
            p.secondary_foreground
        } else {
            p.subtle_text
        };
        let dot_color = if item.has_conflict {
            Some(p.warning)
        } else if is_git {
            Some(p.accent)
        } else if !is_managed {
            Some(p.warning)
        } else {
            None
        };

        let on_select = cx.listener(move |this, _, _, cx| {
            if is_managed {
                this.runtime.selected_skill = Some(skill_id.clone());
                this.runtime.selected_external_skill = None;
            } else {
                this.runtime.selected_external_skill = Some(skill_id.clone());
                this.runtime.selected_skill = None;
            }
            this.runtime.expand_skill_summary = false;
            this.runtime.expand_skill_md = false;
            cx.notify();
        });

        with_focus_visible(move |show_focus| {
            div()
                .id(SharedString::from(format!(
                    "skill-row-{}-{display_title}",
                    if is_managed { "m" } else { "e" }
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
                                .gap(ui_length(6.0))
                                .when_some(dot_color, |r, dc| r.child(status_dot(dc, None, false)))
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
                                        .child(display_title.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .px(ui_length(6.5))
                                .py(ui_length(1.0))
                                .rounded(ui_length(5.0))
                                .bg(sec_bg)
                                .text_size(ui_length(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(badge_fg.to_hsla())
                                .child(badge_text),
                        ),
                )
                .child(
                    div().w_full().min_w_0().flex().child(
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

    fn render_skill_detail_pane(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        item: &CatalogSkillItem,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let is_managed = item.is_managed;
        let is_git = matches!(item.attribution, SkillAttribution::ManagedGit { .. });
        let can_consolidate = is_managed
            && item.exists_on_disk
            && matches!(
                item.attribution,
                SkillAttribution::ManagedLocalExternal { .. }
                    | SkillAttribution::ManagedExternal { .. }
            );
        let is_pulling = self.runtime.pulling_git_skill.as_deref() == Some(item.id.as_str());
        let display_dir = item
            .canonical_dir
            .as_ref()
            .unwrap_or(&item.authoritative_dir);
        let dir_for_open = display_dir.clone();
        let dir_str = display_dir.display().to_string();
        let short_dir = self.paths.shorten_home(display_dir);

        let skill_id_for_del = item.id.clone();
        let skill_id_for_edit = item.id.clone();
        let skill_id_for_git = item.id.clone();
        let skill_id_for_consolidate = item.id.clone();
        let skill_id_for_adopt_link = item.id.clone();
        let skill_id_for_adopt_copy = item.id.clone();
        let dir_for_adopt_link = item.authoritative_dir.clone();
        let dir_for_adopt_copy = item.authoritative_dir.clone();

        // Provenance chip + tags (all strictly non-shrinking & single-line)
        let (prov_text, prov_color) = match &item.attribution {
            SkillAttribution::ManagedStore => {
                (loc.tr("标准目录", "Standard Store").to_string(), p.accent)
            }
            SkillAttribution::ManagedLocalExternal { short_path } => (
                format!("{}: {short_path}", loc.tr("外部链接", "Linked")),
                p.warning,
            ),
            SkillAttribution::ManagedGit { commit, .. } => (
                match commit {
                    Some(sha) if !sha.is_empty() => format!("Git · {}", &sha[..sha.len().min(7)]),
                    _ => "Git".to_string(),
                },
                p.accent,
            ),
            SkillAttribution::ManagedExternal { source_id } => (
                format!("{}: {source_id}", loc.tr("外部源", "Source")),
                p.warning,
            ),
            SkillAttribution::ExternalDiscovered { primary_label } => (
                format!("{} · {primary_label}", loc.tr("外部发现", "External")),
                p.warning,
            ),
        };
        let prov_badge = div()
            .flex_none()
            .whitespace_nowrap()
            .px(ui_length(8.5))
            .py(ui_length(2.5))
            .rounded(ui_length(6.0))
            .bg(prov_color.alpha(0.14))
            .border_1()
            .border_color(prov_color.alpha(0.28).to_hsla())
            .text_size(ui_length(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(prov_color.to_hsla())
            .child(prov_text);

        let mut meta_chips: Vec<AnyElement> = Vec::new();
        for t in item.tags.iter().take(5) {
            meta_chips.push(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .px(ui_length(7.5))
                    .py(ui_length(2.0))
                    .rounded(ui_length(5.5))
                    .bg(p.secondary)
                    .text_size(ui_length(10.8))
                    .text_color(p.muted.to_hsla())
                    .child(format!("#{t}"))
                    .into_any_element(),
            );
        }

        let detected_set = self.detected_agent_set();
        let skill_capable_detected: Vec<AgentId> = AgentId::ALL
            .into_iter()
            .filter(|a| a.supports_skills() && detected_set.contains(a))
            .collect();
        let skill_capable_undetected: Vec<AgentId> = AgentId::ALL
            .into_iter()
            .filter(|a| a.supports_skills() && !detected_set.contains(a))
            .collect();
        let active_detected_cnt = skill_capable_detected
            .iter()
            .filter(|&&a| item.agents.contains(&a) || item.active_via_universal_agents.contains(&a))
            .count();

        // L1 Section: Client Enablement (for Managed) OR Adopt Banner (for External)
        let primary_focus_card: AnyElement = if is_managed {
            let build_matrix = |agents: &[AgentId], cx: &mut Context<Self>| -> gpui::Div {
                let mut matrix = div().w_full().flex().flex_col().gap(ui_length(10.0));
                let cols = layout.matrix_columns();
                for pair in agents.chunks(cols) {
                    let mut row = div().w_full().flex().gap(ui_length(10.0));
                    for &agent in pair {
                        let direct_on = item.agents.contains(&agent);
                        let via_universal =
                            !direct_on && item.active_via_universal_agents.contains(&agent);
                        let drifted = self
                            .runtime
                            .scan_report
                            .agents
                            .iter()
                            .find(|a| a.agent == agent)
                            .is_some_and(|s| {
                                s.drifted_skills.iter().any(|d| d.skill_id == item.id)
                            });

                        let subtitle = if drifted {
                            loc.tr("检测到偏移 · 点击重新挂载", "Drifted · Click to repair")
                        } else if direct_on {
                            loc.tr("已启用 · 技能已直接挂载", "Enabled · Mounted directly")
                        } else if via_universal {
                            loc.tr(
                                "已通过 ~/.agents/skills 生效",
                                "Active via ~/.agents/skills",
                            )
                        } else {
                            loc.tr("未启用 · 点击立即挂载", "Disabled · Click to mount")
                        };
                        let sid = item.id.clone();
                        row = row.child(div().flex_1().min_w_0().child(ergonomic_switch_tile(
                            p,
                            SharedString::from(format!("skill-agent-switch-{sid}-{agent}")),
                            direct_on || via_universal,
                            !item.exists_on_disk,
                            agent.display_name(),
                            subtitle,
                            Some(agent.subtitle().into()),
                            cx.listener(move |this, _, _, cx| {
                                this.toggle_skill_on_agent(&sid, agent, !direct_on, cx);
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

            let sid_universal = item.id.clone();
            let is_resident_in_universal = self
                .paths
                .is_materialized_in_standard_skills_store(&item.authoritative_dir);
            let universal_on = item.universal || is_resident_in_universal;
            let sid_batch_all = item.id.clone();
            let sid_batch_off = item.id.clone();
            let detected_targets_for_all: BTreeSet<AgentId> =
                skill_capable_detected.iter().copied().collect();
            let show_other = self.runtime.show_undetected_agents;
            let other_cnt = skill_capable_undetected.len();

            let detected_matrix = build_matrix(&skill_capable_detected, cx);
            let undetected_matrix = build_matrix(&skill_capable_undetected, cx);

            surface_card(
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
                                                "点击整张卡片即刻挂载或卸载（仅展示支持 Skills 的客户端）",
                                                "Click any tile to mount immediately (MCP-only clients hidden)",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(6.0))
                                    .child(button(
                                        "skill-batch-enable-detected",
                                        p,
                                        loc.tr("全部已检出启用", "Enable All Detected"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Check),
                                        false,
                                        !item.exists_on_disk || detected_targets_for_all.is_empty(),
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.batch_set_skill_targets(
                                                &sid_batch_all,
                                                true,
                                                detected_targets_for_all.clone(),
                                                cx,
                                            );
                                        }),
                                    ))
                                    .child(button(
                                        "skill-batch-disable-all",
                                        p,
                                        loc.tr("全部停用", "Disable All"),
                                        ButtonVariant::Ghost,
                                        ButtonSize::Small,
                                        None,
                                        false,
                                        (!item.universal || is_resident_in_universal)
                                            && item.agents.is_empty(),
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.batch_set_skill_targets(
                                                &sid_batch_off,
                                                false,
                                                BTreeSet::new(),
                                                cx,
                                            );
                                        }),
                                    )),
                            ),
                    )
                    // Default Standard Directory (~/.agents/skills) tile
                    .child(ergonomic_switch_tile(
                        p,
                        SharedString::from(format!("skill-universal-switch-{}", item.id)),
                        universal_on,
                        !item.exists_on_disk || is_resident_in_universal,
                        loc.tr("默认标准目录 (~/.agents/skills)", "Standard Directory (~/.agents/skills)"),
                        if is_resident_in_universal {
                            loc.tr(
                                "已原位存储于标准目录 · 兼容 ~/.agents/skills 的客户端自动生效",
                                "Stored directly in standard directory · Auto-read by compatible clients",
                            )
                        } else if universal_on {
                            loc.tr(
                                "已挂载 · Codex / Gemini / Antigravity / Cursor / OpenCode 等自动共享",
                                "Mounted · Shared automatically across universal-capable clients",
                            )
                        } else {
                            loc.tr(
                                "开启后将该外部源技能链接至 ~/.agents/skills 供主流客户端共享",
                                "Link this external skill into ~/.agents/skills for compatible clients",
                            )
                        },
                        Some("~/.agents/skills/".into()),
                        cx.listener(move |this, _, _, cx| {
                            if !is_resident_in_universal {
                                this.toggle_skill_universal(&sid_universal, !universal_on, cx);
                            }
                        }),
                    ))
                    .when(!skill_capable_detected.is_empty(), |col| {
                        let det_cnt = skill_capable_detected.len();
                        let det_hdr = match loc {
                            UiLocale::ZhCn => {
                                format!("已检出客户端（{active_detected_cnt}/{det_cnt} 已生效）")
                            }
                            UiLocale::EnUs => {
                                format!("Detected Clients ({active_detected_cnt}/{det_cnt} active)")
                            }
                        };
                        col.child(
                            div()
                                .w_full()
                                .pt(ui_length(2.0))
                                .flex()
                                .items_center()
                                .gap(ui_length(8.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .text_size(ui_length(11.2))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.subtle_text.to_hsla())
                                        .child(det_hdr),
                                )
                                .child(div().flex_1().h(px(1.0)).bg(p.border_subtle)),
                        )
                        .child(detected_matrix)
                    })
                    .when(other_cnt > 0, |col| {
                        let lbl = match (loc, show_other) {
                            (UiLocale::ZhCn, false) => format!("展开其余 {other_cnt} 个未检出客户端"),
                            (UiLocale::ZhCn, true) => format!("收起 {other_cnt} 个未检出客户端"),
                            (UiLocale::EnUs, false) => format!("Show {other_cnt} undetected clients"),
                            (UiLocale::EnUs, true) => format!("Hide {other_cnt} undetected clients"),
                        };
                        col.child(
                            div().w_full().flex().justify_start().child(button(
                                "skill-toggle-undetected-matrix",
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
                            "skill-undetected-matrix-collapse",
                            show_other,
                            DURATION_FAST,
                            undetected_matrix,
                        ))
                    }),
            )
            .into_any_element()
        } else {
            surface_card(
                p,
                14.0,
                p.warning.alpha(0.40),
                div()
                    .w_full()
                    .min_w_0()
                    .p(ui_length(18.0))
                    .flex()
                    .flex_col()
                    .gap(ui_length(12.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(status_dot(p.warning, None, false))
                            .child(
                                div()
                                    .text_size(ui_length(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text.to_hsla())
                                    .child(loc.tr(
                                        "外部发现的未纳管技能",
                                        "Externally Discovered Unmanaged Skill",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(ui_length(12.2))
                            .line_height(ui_length(18.0))
                            .text_color(p.muted.to_hsla())
                            .child(loc.tr(
                                "该技能位于外部目录中，尚未纳入 Preen 统一管理。选择「原位纳管」保留原路径零拷贝实时同步，或选择「复制到统一仓库」集中托管。",
                                "Discovered outside Preen's registry. Adopt In-Place for zero-copy live edits, or Import to Store for centralized backups.",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(ui_length(8.0))
                            .child(button(
                                "skill-adopt-link-btn",
                                p,
                                loc.tr("原位纳管（零拷贝）", "Adopt In-Place"),
                                ButtonVariant::Primary,
                                ButtonSize::Small,
                                Some(IconName::Link),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.adopt_external_skill_ui(
                                        &dir_for_adopt_link,
                                        &skill_id_for_adopt_link,
                                        AdoptMode::LinkInPlace,
                                        cx,
                                    );
                                }),
                            ))
                            .child(button(
                                "skill-adopt-copy-btn",
                                p,
                                loc.tr("复制到统一仓库", "Import to Store"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Download),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.adopt_external_skill_ui(
                                        &dir_for_adopt_copy,
                                        &skill_id_for_adopt_copy,
                                        AdoptMode::CopyToStore,
                                        cx,
                                    );
                                }),
                            )),
                    ),
            )
            .into_any_element()
        };

        // Categorized package files summary
        let pkg = &item.package_files;
        for (label, list) in [
            ("scripts", &pkg.scripts),
            ("references", &pkg.references),
            ("assets", &pkg.assets),
            ("other", &pkg.other_files),
        ] {
            if !list.is_empty() {
                meta_chips.push(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .px(ui_length(7.5))
                        .py(ui_length(2.0))
                        .rounded(ui_length(5.5))
                        .bg(p.secondary)
                        .font_family("monospace")
                        .text_size(ui_length(10.8))
                        .text_color(p.muted.to_hsla())
                        .child(format!("{label}/ ({})", list.len()))
                        .into_any_element(),
                );
            }
        }

        // Smart description clamping so dense 15-line prompt descriptions don't push Client Enablement off-screen
        let clean_summary = item.summary.trim();
        let summary_is_long =
            clean_summary.chars().count() > 140 || clean_summary.lines().count() > 2;
        let summary_expanded = self.runtime.expand_skill_summary;

        // Expandable SKILL.md preview
        let total_lines = item.markdown_body.lines().count();
        let is_expanded = self.runtime.expand_skill_md;
        let can_expand = total_lines > 28;
        let full_md_for_copy = item.markdown_body.clone();
        let body_preview = if item.markdown_body.is_empty() {
            loc.tr("（SKILL.md 暂无正文内容）", "(SKILL.md body is empty)")
                .to_string()
        } else if is_expanded || !can_expand {
            item.markdown_body.clone()
        } else {
            item.markdown_body
                .lines()
                .take(28)
                .collect::<Vec<_>>()
                .join("\n")
        };

        let header_icon = if is_git {
            IconName::Code
        } else {
            IconName::FileText
        };

        // Top Overview Header Card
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
                // Row 1: Single-line balanced Title + Non-wrapping Badge (Left) & Compact Actions (Right)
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
                                .min_w(ui_length(220.0))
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
                                        .bg(prov_color.alpha(0.13))
                                        .border_1()
                                        .border_color(prov_color.alpha(0.24).to_hsla())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(svg_icon(header_icon, 15.0, prov_color)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_size(ui_length(18.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.text.to_hsla())
                                        .line_clamp(1)
                                        .text_ellipsis()
                                        .child(item.id.clone()),
                                )
                                .child(prov_badge),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_length(6.0))
                                .when(can_consolidate, |row| {
                                    let syncing = self.runtime.syncing_background;
                                    row.child(button_with_spinner(
                                        "skill-detail-consolidate-store-btn",
                                        p,
                                        if syncing {
                                            loc.tr("迁入中…", "Moving…")
                                        } else {
                                            loc.tr("迁入标准目录", "Move to Store")
                                        },
                                        ButtonVariant::Primary,
                                        ButtonSize::Small,
                                        Some(IconName::Download),
                                        syncing,
                                        false,
                                        syncing,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.consolidate_skill_to_store_ui(
                                                &skill_id_for_consolidate,
                                                cx,
                                            );
                                        }),
                                    ))
                                })
                                .when(is_managed && item.id == BUILTIN_PREEN_SKILL_ID, |row| {
                                    row.child(button(
                                        "skill-detail-sync-builtin-preen-btn",
                                        p,
                                        loc.tr("同步官方最新版", "Sync Built-in"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Refresh),
                                        false,
                                        false,
                                        None,
                                        cx.listener(|this, _, _, cx| {
                                            this.install_or_update_builtin_preen_skill_ui(
                                                false, cx,
                                            );
                                        }),
                                    ))
                                })
                                .when(is_managed && is_git, |row| {
                                    row.child(button_with_spinner(
                                        "skill-detail-git-pull-btn",
                                        p,
                                        if is_pulling {
                                            loc.tr("更新中…", "Pulling…")
                                        } else {
                                            loc.tr("拉取更新", "Pull Update")
                                        },
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Refresh),
                                        is_pulling,
                                        false,
                                        is_pulling,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.trigger_git_skill_pull(
                                                skill_id_for_git.clone(),
                                                cx,
                                            );
                                        }),
                                    ))
                                })
                                .child(button(
                                    "skill-detail-open-dir-btn",
                                    p,
                                    loc.tr("打开目录", "Open Folder"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::FolderOpen),
                                    false,
                                    !item.exists_on_disk,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_path_in_system(&dir_for_open, cx);
                                    }),
                                ))
                                .when(is_managed, |row| {
                                    row.child(button(
                                        "skill-detail-edit-meta-btn",
                                        p,
                                        loc.tr("编辑", "Edit"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Edit),
                                        false,
                                        false,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_skill_edit_meta(&skill_id_for_edit, cx);
                                        }),
                                    ))
                                    .child(button(
                                        "skill-detail-delete-btn",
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
                                                Some(ActiveModal::ConfirmDeleteSkill {
                                                    skill_id: skill_id_for_del.clone(),
                                                });
                                            cx.notify();
                                        }),
                                    ))
                                }),
                        ),
                )
                // Row 2: Full-width readable description with 2-line default clamp + expand toggle
                .when(!clean_summary.is_empty(), |col| {
                    let toggle_lbl = if summary_expanded {
                        loc.tr("收起简介", "Show less")
                    } else {
                        loc.tr("展开完整简介", "Show full description")
                    };
                    let toggle_icon = if summary_expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };
                    let toggle_c = p.accent;
                    let toggle_hov = p.hover;
                    col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(ui_length(4.0))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_size(ui_length(12.5))
                                    .line_height(ui_length(19.5))
                                    .text_color(p.muted.to_hsla())
                                    .when(summary_is_long && !summary_expanded, |d| {
                                        d.line_clamp(2).text_ellipsis()
                                    })
                                    .child(clean_summary.to_string()),
                            )
                            .when(summary_is_long, |d| {
                                d.child(
                                    div().w_full().flex().justify_start().child(
                                        div()
                                            .id("skill-toggle-summary-clamp")
                                            .px(ui_length(6.0))
                                            .py(ui_length(2.0))
                                            .ml(ui_length(-6.0))
                                            .rounded(ui_length(5.0))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(toggle_hov))
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(4.0))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.runtime.expand_skill_summary =
                                                    !this.runtime.expand_skill_summary;
                                                cx.notify();
                                            }))
                                            .child(svg_icon(toggle_icon, 12.0, toggle_c))
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_size(ui_length(11.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(toggle_c.to_hsla())
                                                    .child(toggle_lbl),
                                            ),
                                    ),
                                )
                            }),
                    )
                })
                // Conflict or parse warnings surfaced cleanly inside overview card
                .when(item.has_conflict, |col| {
                    col.child(
                        div()
                            .w_full()
                            .px(ui_length(10.0))
                            .py(ui_length(7.0))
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
                                    .text_size(ui_length(11.5))
                                    .text_color(p.warning.to_hsla())
                                    .child(match loc {
                                        UiLocale::ZhCn => format!(
                                            "检测到同名技能在 {} 处目录内容不一致，请确认以哪一处为准。",
                                            item.locations.len()
                                        ),
                                        UiLocale::EnUs => format!(
                                            "Divergent content found across {} directories for this skill ID.",
                                            item.locations.len()
                                        ),
                                    }),
                            ),
                    )
                })
                .when(!item.parse_warnings.is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(ui_length(11.2))
                            .text_color(p.warning.to_hsla())
                            .child(item.parse_warnings.join(" · ")),
                    )
                })
                // Row 3: Hairline-separated compact Path + Copy + Git Upstream / Resource chips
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
                        .child(
                            div()
                                .flex_1()
                                .min_w(ui_length(220.0))
                                .flex()
                                .items_center()
                                .gap(ui_length(6.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .child(svg_icon(IconName::Folders, 13.0, p.subtle_text)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .font_family("monospace")
                                        .text_size(ui_length(11.5))
                                        .text_color(p.subtle_text.to_hsla())
                                        .truncate()
                                        .child(format!("{short_dir}/SKILL.md")),
                                )
                                .child(div().flex_none().child(button(
                                    "skill-copy-dir-btn",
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
                                            dir_str.clone(),
                                        ));
                                        let msg = this
                                            .ui_prefs
                                            .locale
                                            .tr("已复制技能目录路径", "Copied skill folder path");
                                        this.show_toast_toned(msg, ToastTone::Info, cx);
                                    }),
                                ))),
                        )
                        .when(!meta_chips.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(ui_length(5.0))
                                    .children(meta_chips),
                            )
                        }),
                )
                .when_some(item.git_repo.clone(), |col, repo_url| {
                    let sub = item
                        .git_subpath
                        .as_deref()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    col.child(
                        div()
                            .w_full()
                            .font_family("monospace")
                            .text_size(ui_length(11.3))
                            .text_color(p.muted.to_hsla())
                            .truncate()
                            .child(format!("Git: {repo_url}{sub}")),
                    )
                }),
        );

        // Bottom SKILL.md Document Preview Card
        let md_preview_card = surface_card(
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
                                .items_center()
                                .gap(ui_length(8.0))
                                .child(
                                    div()
                                        .text_size(ui_length(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text.to_hsla())
                                        .child(loc.tr("SKILL.md 正文预览", "SKILL.md Preview")),
                                )
                                .when(total_lines > 0, |r| {
                                    r.child(
                                        div()
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .px(ui_length(7.0))
                                            .py(ui_length(1.5))
                                            .rounded(ui_length(5.0))
                                            .bg(p.secondary)
                                            .font_family("monospace")
                                            .text_size(ui_length(10.8))
                                            .text_color(p.subtle_text.to_hsla())
                                            .child(match loc {
                                                UiLocale::ZhCn => format!("{total_lines} 行"),
                                                UiLocale::EnUs => format!("{total_lines} lines"),
                                            }),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(ui_length(6.0))
                                .when(!full_md_for_copy.is_empty(), |r| {
                                    r.child(button(
                                        "skill-copy-markdown-btn",
                                        p,
                                        loc.tr("复制正文", "Copy Content"),
                                        ButtonVariant::Ghost,
                                        ButtonSize::Small,
                                        Some(IconName::Copy),
                                        false,
                                        false,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                full_md_for_copy.clone(),
                                            ));
                                            let msg = this
                                                .ui_prefs
                                                .locale
                                                .tr("已复制 SKILL.md 正文", "Copied SKILL.md body");
                                            this.show_toast_toned(msg, ToastTone::Info, cx);
                                        }),
                                    ))
                                })
                                .when(can_expand, |r| {
                                    let btn_lbl = match (loc, is_expanded) {
                                        (UiLocale::ZhCn, false) => "展开全文".to_string(),
                                        (UiLocale::ZhCn, true) => "收起预览".to_string(),
                                        (UiLocale::EnUs, false) => "Expand All".to_string(),
                                        (UiLocale::EnUs, true) => "Collapse".to_string(),
                                    };
                                    r.child(button(
                                        "skill-toggle-expand-md",
                                        p,
                                        btn_lbl,
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(if is_expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        }),
                                        false,
                                        false,
                                        None,
                                        cx.listener(|this, _, _, cx| {
                                            this.runtime.expand_skill_md =
                                                !this.runtime.expand_skill_md;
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
                        .rounded(ui_length(10.0))
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .bg(p.console_bg)
                        .p(ui_length(14.0))
                        .font_family("monospace")
                        .text_size(ui_length(12.0))
                        .line_height(ui_length(19.0))
                        .text_color(p.text.alpha(0.90).to_hsla())
                        .child(body_preview),
                ),
        );

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(ui_length(16.0))
            .child(header_card)
            .child(primary_focus_card)
            .child(md_preview_card)
    }
}
