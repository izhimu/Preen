//! View 2: Skills Studio — Left `282px` searchable 2-line list + Right detail workbench with
//! 2-column Fitts's-law whole-card per-Agent instant switches, Git pull update, open in system
//! folder/editor, metadata edit, and `console_bg` `SKILL.md` preview.

use gpui::{AnyElement, ClipboardItem, Context, FontWeight, SharedString, div, prelude::*, px};
use perch_ui::{
    IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, button, button_with_spinner, empty_state, ergonomic_switch_tile,
        segmented_pill_group, segmented_pill_item_sized, surface_card,
    },
    motion::with_focus_visible,
    ui_length,
};

use crate::{
    core::{
        model::{AgentId, SkillInspection},
        skill_store::inspect_skill,
    },
    gui::{
        state::{ActiveModal, SkillListFilter},
        views::PreenAppView,
    },
};

impl PreenAppView {
    pub(super) fn render_skills_view(
        &self,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let query = self
            .skill_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        let filter = self.runtime.skill_filter;

        let all_inspected: Vec<SkillInspection> = self
            .config
            .skills
            .iter()
            .map(|(id, entry)| inspect_skill(&self.paths, id, entry))
            .collect();

        let filtered: Vec<SkillInspection> = all_inspected
            .iter()
            .filter(|item| match filter {
                SkillListFilter::All => true,
                SkillListFilter::Enabled => !item.agents.is_empty(),
                SkillListFilter::Disabled => item.agents.is_empty(),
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
            .collect();

        let active_id = self
            .runtime
            .selected_skill
            .as_ref()
            .filter(|sel| filtered.iter().any(|i| &i.id == *sel))
            .cloned()
            .or_else(|| filtered.first().map(|i| i.id.clone()));

        let selected_info = active_id
            .as_ref()
            .and_then(|id| filtered.iter().find(|i| &i.id == id));

        let filter_pills: Vec<AnyElement> = SkillListFilter::ALL
            .into_iter()
            .map(|f| {
                segmented_pill_item_sized(
                    p,
                    ("skill-filter-pill", f.index()),
                    f.label_localized(loc),
                    None,
                    filter == f,
                    None,
                    true,
                    8.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.skill_filter = f;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let list_rows: Vec<AnyElement> = filtered
            .iter()
            .map(|item| {
                let is_selected = active_id.as_deref() == Some(item.id.as_str());
                self.render_skill_list_row(p, item, is_selected, cx)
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
                    .child(self.skill_search_input.clone())
                    .child(segmented_pill_group(
                        p,
                        "skills-filter-group",
                        filter.index(),
                        true,
                        filter_pills,
                    )),
            )
            .child(
                div()
                    .id("skills-left-list-scroll")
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
                            .child(if self.config.skills.is_empty() {
                                loc.tr(
                                    "暂无已纳管的技能，点击右上角「导入 / 新建」或运行扫描。",
                                    "No managed skills yet. Click Import / New or run a scan.",
                                )
                            } else {
                                loc.tr("没有匹配筛选条件的技能。", "No skills match the current filter.")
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
            .id("skills-right-detail-scroll")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .bg(p.background)
            .p(ui_length(24.0))
            .child(match selected_info {
                Some(info) => self.render_skill_detail_pane(p, info, cx).into_any_element(),
                None => div()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(empty_state(
                        p,
                        IconName::FileText,
                        loc.tr("集中管理本地与 Git SKILL.md 技能包", "Manage Local & Git SKILL.md Packages"),
                        loc.tr(
                            "支持导入本地目录、从 GitHub 仓库拉取或新建模板，并针对 7 大客户端一键挂载软链。",
                            "Import local folders, pull from GitHub repositories, or create templates and mount across 7 AI clients.",
                        ),
                    ))
                    .into_any_element(),
            });

        div().w_full().h_full().flex().child(left_rail).child(right_detail)
    }

    fn render_skill_list_row(
        &self,
        p: &ThemePalette,
        item: &SkillInspection,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let skill_id = item.id.clone();
        let display_title = item.id.clone();
        let summary = item.summary.clone();
        let enabled_cnt = item.agents.len();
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
            this.runtime.selected_skill = Some(skill_id.clone());
            cx.notify();
        });

        with_focus_visible(move |show_focus| {
            div()
                .id(SharedString::from(format!("skill-row-{display_title}")))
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
                                .child(display_title.clone()),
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
                        .text_size(ui_length(11.5))
                        .text_color(muted_c.to_hsla())
                        .truncate()
                        .child(summary),
                )
                .into_any_element()
        })
        .into_any_element()
    }

    fn render_skill_detail_pane(
        &self,
        p: &ThemePalette,
        info: &SkillInspection,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let skill_id_for_del = info.id.clone();
        let skill_id_for_edit = info.id.clone();
        let skill_id_for_git = info.id.clone();
        let dir_for_open = info.resolved_dir.clone();
        let dir_str = info.resolved_dir.display().to_string();
        let short_dir = self.paths.shorten_home(&info.resolved_dir);
        let is_git = info.source_kind == "git";
        let is_pulling = self.runtime.pulling_git_skill.as_deref() == Some(info.id.as_str());

        // L1 Primary Focus: 2-column whole-card ergonomic Agent switches
        let mut agent_matrix = div().w_full().flex().flex_col().gap(ui_length(10.0));
        for pair in AgentId::ALL.chunks(2) {
            let mut row = div().w_full().flex().gap(ui_length(10.0));
            for &agent in pair {
                let is_on = info.agents.contains(&agent);
                let subtitle = if is_on {
                    loc.tr("已启用 · 技能已挂载", "Enabled · Skill mounted")
                } else {
                    loc.tr("未启用 · 点击立即挂载", "Disabled · Click to mount")
                };
                let sid = info.id.clone();
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(ergonomic_switch_tile(
                            p,
                            SharedString::from(format!("skill-agent-switch-{sid}-{agent}")),
                            is_on,
                            !info.exists_on_disk,
                            agent.display_name(),
                            subtitle,
                            Some(agent.subtitle().into()),
                            cx.listener(move |this, _, _, cx| {
                                this.toggle_skill_on_agent(&sid, agent, !is_on, cx);
                            }),
                        )),
                );
            }
            if pair.len() == 1 {
                row = row.child(div().flex_1().min_w_0());
            }
            agent_matrix = agent_matrix.child(row);
        }

        let mut tag_chips: Vec<AnyElement> = Vec::new();
        if is_git {
            let git_badge_text = match &info.git_commit {
                Some(sha) if !sha.is_empty() => format!("Git · {}", &sha[..sha.len().min(7)]),
                _ => "Git".to_string(),
            };
            tag_chips.push(
                div()
                    .px(ui_length(8.0))
                    .py(ui_length(2.5))
                    .rounded(ui_length(5.5))
                    .bg(p.accent.alpha(0.14))
                    .text_size(ui_length(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.accent.to_hsla())
                    .child(git_badge_text)
                    .into_any_element(),
            );
        }
        for t in info.tags.iter().take(5) {
            tag_chips.push(
                div()
                    .px(ui_length(8.0))
                    .py(ui_length(2.5))
                    .rounded(ui_length(5.5))
                    .bg(p.secondary)
                    .text_size(ui_length(11.0))
                    .text_color(p.muted.to_hsla())
                    .child(t.clone())
                    .into_any_element(),
            );
        }

        let body_preview = if info.markdown_body.is_empty() {
            loc.tr("（SKILL.md 暂无正文内容）", "(SKILL.md body is empty)")
                .to_string()
        } else {
            info.markdown_body
                .lines()
                .take(36)
                .collect::<Vec<_>>()
                .join("\n")
        };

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
                                    .flex_wrap()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(18.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.text.to_hsla())
                                            .child(info.id.clone()),
                                    )
                                    .children(tag_chips),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(12.5))
                                    .text_color(p.muted.to_hsla())
                                    .child(info.summary.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(ui_length(8.0))
                            .when(is_git, |row| {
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
                                        this.trigger_git_skill_pull(skill_id_for_git.clone(), cx);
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
                                !info.exists_on_disk,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.open_path_in_system(&dir_for_open, cx);
                                }),
                            ))
                            .child(button(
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
                                    this.active_modal = Some(ActiveModal::ConfirmDeleteSkill {
                                        skill_id: skill_id_for_del.clone(),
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
                                    .child(loc.tr("客户端启用状态", "Client Enablement")),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(11.5))
                                    .text_color(p.subtle_text.to_hsla())
                                    .child(loc.tr(
                                        "点击整张卡片即刻挂载或卸载",
                                        "Click the entire tile to mount or unmount immediately",
                                    )),
                            ),
                    )
                    .child(agent_matrix),
            ))
            // L3 Technical Recess: Storage Path, Upstream Git Repo, Ancillary Files & SKILL.md Body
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
                                    .text_size(ui_length(11.8))
                                    .text_color(p.subtle_text.to_hsla())
                                    .truncate()
                                    .child(format!("{short_dir}/SKILL.md")),
                            )
                            .child(button(
                                "skill-copy-dir-btn",
                                p,
                                loc.tr("复制路径", "Copy Path"),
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
                                    this.show_toast(msg, cx);
                                }),
                            )),
                    )
                    .when_some(info.git_repo.clone(), |col, repo_url| {
                        let sub = info
                            .git_subpath
                            .as_deref()
                            .map(|s| format!(" ({s})"))
                            .unwrap_or_default();
                        col.child(
                            div()
                                .font_family("monospace")
                                .text_size(ui_length(11.5))
                                .text_color(p.muted.to_hsla())
                                .truncate()
                                .child(format!("Upstream: {repo_url}{sub}")),
                        )
                    })
                    .when(!info.ancillary_files.is_empty(), |col| {
                        let prefix = loc.tr("附属资源", "Files");
                        col.child(
                            div()
                                .text_size(ui_length(11.5))
                                .text_color(p.muted.to_hsla())
                                .child(format!(
                                    "{prefix}（{}）：{}",
                                    info.ancillary_files.len(),
                                    info.ancillary_files.join(" · ")
                                )),
                        )
                    })
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(
                        div()
                            .w_full()
                            .font_family("monospace")
                            .text_size(ui_length(12.0))
                            .line_height(ui_length(19.0))
                            .text_color(p.text.alpha(0.90).to_hsla())
                            .child(body_preview),
                    ),
            )
    }
}
