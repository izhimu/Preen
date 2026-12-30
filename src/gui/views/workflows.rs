//! View 6: Deterministic Stage DAG Workflows & Role Routing Workbench (`PrimaryView::Workflows`):
//! - Left `286px` rail with dual-mode segmented switch (`阶段流水线 Pipelines` | `角色路由表 Role Routing`),
//!   live search, and active winner / compiled-client ratio badges.
//! - Right workbench in **Pipelines** mode:
//!   1. Structured Stage Swimlane Pipeline Builder (`Triage -> Interactive Discuss -> Spec Doc ->
//!      Code Dev -> Test Verify Loop -> Delivery`) showing each stage's live resolved `(Agent, Model)`
//!      badge, artifact/test gates, inline reorder (`↑`/`↓`), role cycling, worktree
//!      gate toggles, and 1-click TOML source preview / import & export.
//!   2. Sidecar Protocol Cross-Agent Trigger Matrix compiling `.toml`, `.md`, and manual-invoke
//!      `SKILL.md` triggers. Hosts execute agents and own worktrees; Preen owns state and gates.
//! - Right workbench in **Role Routing** mode:
//!   Live deterministic winner banner (`preen route pick`), intent match tags, ordered fallback
//!   candidate ladder with up/down priority reordering, and 1-click sync of `~/.agents/skills/preen-routing-policy/SKILL.md`.

use chrono::Utc;
use gpui::{
    AnyElement, AnyView, App, ClipboardItem, Context, FontWeight, Render, SharedString, Window,
    div, prelude::*,
};
use perch_ui::{
    Color, IconName, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, button, empty_state, ergonomic_switch_tile,
        segmented_pill_group, status_dot, surface_card,
    },
    icons::svg_icon,
    motion::with_focus_visible,
    ui_length,
};

use crate::{
    core::{
        model::AgentId,
        provider_quota::{RoutingRoleConfig, resolve_role_route},
        registry::with_locked_registry_and_ledger,
        workflow::{
            WorkflowDefinition, WorkflowStageKind, save_workflow_definition, scan_workflows_store,
            set_workflow_agent_enabled, sync_global_routing_policy_skill,
            workflow_target_format_label,
        },
    },
    gui::{
        state::{ActiveModal, ToastTone, UiLocale, WorkflowSubMode},
        views::{PreenAppView, centered_segmented_pill_item, ellipsize_single_line},
    },
};

impl PreenAppView {
    pub(super) fn filtered_workflows(&self, cx: &Context<Self>) -> Vec<WorkflowDefinition> {
        let query = self
            .workflow_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        self.runtime
            .workflows_catalog
            .iter()
            .filter(|w| {
                if query.is_empty() {
                    return true;
                }
                w.id.to_ascii_lowercase().contains(&query)
                    || w.name.to_ascii_lowercase().contains(&query)
                    || w.description.to_ascii_lowercase().contains(&query)
            })
            .cloned()
            .collect()
    }

    pub(super) fn filtered_routing_roles(
        &self,
        cx: &Context<Self>,
    ) -> Vec<(String, RoutingRoleConfig)> {
        let query = self
            .workflow_search_input
            .read(cx)
            .text()
            .trim()
            .to_ascii_lowercase();
        self.config
            .routing
            .roles
            .iter()
            .filter(|(id, cfg)| {
                if query.is_empty() {
                    return true;
                }
                id.to_ascii_lowercase().contains(&query)
                    || cfg.description.to_ascii_lowercase().contains(&query)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    fn toggle_workflow_on_agent_ui(
        &mut self,
        workflow_id: &str,
        agent: AgentId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let Some(def) = self
            .runtime
            .workflows_catalog
            .iter()
            .find(|w| w.id == workflow_id)
            .cloned()
        else {
            return;
        };
        let paths = self.paths.clone();
        match with_locked_registry_and_ledger(&paths, |cfg, led| {
            let retention = cfg.settings.backup_retention;
            let reg_entry = cfg.workflows.entry(workflow_id.to_string()).or_default();
            set_workflow_agent_enabled(
                &paths,
                &def,
                reg_entry,
                &mut led.managed_workflows,
                retention,
                agent,
                enabled,
            )
        }) {
            Ok((written_opt, fresh_cfg, fresh_ledger)) => {
                self.config = fresh_cfg;
                self.ledger = fresh_ledger;
                self.rebuild_local_caches();
                let msg = match (enabled, written_opt, loc) {
                    (true, Some(p), UiLocale::ZhCn) => format!(
                        "已编译挂载至 {} ({})",
                        agent.display_name(),
                        self.paths.shorten_home(&p)
                    ),
                    (true, Some(p), UiLocale::EnUs) => format!(
                        "Compiled workflow to {} ({})",
                        agent.display_name(),
                        self.paths.shorten_home(&p)
                    ),
                    (false, _, UiLocale::ZhCn) => {
                        format!("已从 {} 卸载工作流触发入口", agent.display_name())
                    }
                    (false, _, UiLocale::EnUs) => {
                        format!("Unmounted workflow trigger from {}", agent.display_name())
                    }
                    _ => String::new(),
                };
                if !msg.is_empty() {
                    self.show_toast_toned(msg, ToastTone::Success, cx);
                }
            }
            Err(err) => {
                self.show_toast_toned(err.to_string(), ToastTone::Error, cx);
            }
        }
    }

    fn enable_workflow_on_all_detected_ui(&mut self, workflow_id: &str, cx: &mut Context<Self>) {
        let detected: Vec<AgentId> = self
            .detected_agent_set()
            .into_iter()
            .filter(|a| !matches!(a, AgentId::ClaudeDesktop | AgentId::Zed))
            .collect();
        if detected.is_empty() {
            return;
        }
        let Some(def) = self
            .runtime
            .workflows_catalog
            .iter()
            .find(|w| w.id == workflow_id)
            .cloned()
        else {
            return;
        };
        let paths = self.paths.clone();
        let mut ok_cnt = 0usize;
        if let Ok((cnt, fresh_cfg, fresh_ledger)) =
            with_locked_registry_and_ledger(&paths, |cfg, led| {
                let retention = cfg.settings.backup_retention;
                let reg_entry = cfg.workflows.entry(workflow_id.to_string()).or_default();
                let mut count = 0usize;
                for agent in detected {
                    if set_workflow_agent_enabled(
                        &paths,
                        &def,
                        reg_entry,
                        &mut led.managed_workflows,
                        retention,
                        agent,
                        true,
                    )
                    .is_ok()
                    {
                        count += 1;
                    }
                }
                Ok(count)
            })
        {
            ok_cnt = cnt;
            self.config = fresh_cfg;
            self.ledger = fresh_ledger;
        }
        self.rebuild_local_caches();
        let loc = self.ui_prefs.locale;
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已一键编译分发工作流至 {ok_cnt} 款已检出客户端"),
                UiLocale::EnUs => format!("Compiled workflow across {ok_cnt} detected client(s)"),
            },
            ToastTone::Success,
            cx,
        );
    }

    fn mutate_selected_workflow_stage(
        &mut self,
        workflow_id: &str,
        mutate_fn: impl FnOnce(&mut WorkflowDefinition),
        cx: &mut Context<Self>,
    ) {
        let Some(mut def) = self
            .runtime
            .workflows_catalog
            .iter()
            .find(|w| w.id == workflow_id)
            .cloned()
        else {
            return;
        };
        mutate_fn(&mut def);
        if let Err(err) = save_workflow_definition(&self.paths, &def) {
            self.show_toast_toned(err.to_string(), ToastTone::Error, cx);
            return;
        }
        // Re-compile any already-enabled target clients so edits stay live in-place!
        if let Some(reg_entry) = self.config.workflows.get_mut(workflow_id) {
            let enabled_agents: Vec<AgentId> = reg_entry.agents.iter().copied().collect();
            let retention = self.config.settings.backup_retention;
            for agent in enabled_agents {
                let _ = set_workflow_agent_enabled(
                    &self.paths,
                    &def,
                    reg_entry,
                    &mut self.ledger.managed_workflows,
                    retention,
                    agent,
                    true,
                );
            }
            let _ = self.ledger.save(&self.paths);
        }
        self.runtime.workflows_catalog = scan_workflows_store(&self.paths);
        cx.notify();
    }

    fn cycle_stage_role_ui(&mut self, workflow_id: &str, stage_idx: usize, cx: &mut Context<Self>) {
        let mut available_roles: Vec<Option<String>> = vec![None];
        for k in self.config.routing.roles.keys() {
            available_roles.push(Some(k.clone()));
        }
        if available_roles.len() == 1 {
            for r in ["fast", "design", "code", "review"] {
                available_roles.push(Some(r.to_string()));
            }
        }
        self.mutate_selected_workflow_stage(
            workflow_id,
            move |def| {
                if let Some(st) = def.stages.get_mut(stage_idx) {
                    let cur_pos = available_roles
                        .iter()
                        .position(|r| *r == st.role)
                        .unwrap_or(0);
                    let next_pos = (cur_pos + 1) % available_roles.len();
                    st.role = available_roles[next_pos].clone();
                }
            },
            cx,
        );
    }

    fn move_role_candidate_ui(
        &mut self,
        role_id: &str,
        cand_idx: usize,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        if let Some(rcfg) = self.config.routing.roles.get_mut(role_id) {
            let len = rcfg.candidates.len();
            let target = cand_idx as isize + delta;
            if target >= 0 && (target as usize) < len {
                rcfg.candidates.swap(cand_idx, target as usize);
                let _ = self.config.save(&self.paths);
                let _ = sync_global_routing_policy_skill(&self.paths, &self.config.routing);
                cx.notify();
            }
        }
    }

    fn remove_role_candidate_ui(&mut self, role_id: &str, cand_idx: usize, cx: &mut Context<Self>) {
        if let Some(rcfg) = self.config.routing.roles.get_mut(role_id)
            && cand_idx < rcfg.candidates.len()
        {
            rcfg.candidates.remove(cand_idx);
            let _ = self.config.save(&self.paths);
            let _ = sync_global_routing_policy_skill(&self.paths, &self.config.routing);
            cx.notify();
        }
    }

    pub(super) fn render_workflows_view(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let sub_mode = self.runtime.workflow_sub_mode;

        let sub_pills: Vec<AnyElement> = WorkflowSubMode::ALL
            .into_iter()
            .map(|m| {
                centered_segmented_pill_item(
                    p,
                    ("wf-submode-pill", m.index()),
                    m.label_localized(loc),
                    sub_mode == m,
                    6.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.workflow_sub_mode = m;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let (list_rows, right_detail) = match sub_mode {
            WorkflowSubMode::Pipelines => {
                let workflows = self.filtered_workflows(cx);
                let active_id = self
                    .runtime
                    .selected_workflow
                    .as_ref()
                    .filter(|sel| workflows.iter().any(|w| &w.id == *sel))
                    .cloned()
                    .or_else(|| workflows.first().map(|w| w.id.clone()));
                let selected_wf = active_id
                    .as_ref()
                    .and_then(|id| workflows.iter().find(|w| &w.id == id));

                let rows: Vec<AnyElement> = workflows
                    .iter()
                    .map(|wf| {
                        let is_sel = active_id.as_deref() == Some(wf.id.as_str());
                        self.render_workflow_list_row(p, wf, is_sel, cx)
                    })
                    .collect();

                let detail = match selected_wf {
                    Some(wf) => self
                        .render_workflow_pipeline_detail(layout, p, wf, cx)
                        .into_any_element(),
                    None => self.render_workflows_empty_state(p, cx),
                };
                (rows, detail)
            }
            WorkflowSubMode::RoleRouting => {
                let roles = self.filtered_routing_roles(cx);
                let active_role = self
                    .runtime
                    .selected_role
                    .as_ref()
                    .filter(|sel| roles.iter().any(|(id, _)| id == *sel))
                    .cloned()
                    .or_else(|| roles.first().map(|(id, _)| id.clone()));
                let selected_pair = active_role
                    .as_ref()
                    .and_then(|id| roles.iter().find(|(k, _)| k == id));

                let rows: Vec<AnyElement> = roles
                    .iter()
                    .map(|(rid, rcfg)| {
                        let is_sel = active_role.as_deref() == Some(rid.as_str());
                        self.render_role_list_row(p, rid, rcfg, is_sel, cx)
                    })
                    .collect();

                let detail = match selected_pair {
                    Some((rid, rcfg)) => self
                        .render_role_routing_detail(layout, p, rid, rcfg, cx)
                        .into_any_element(),
                    None => self.render_workflows_empty_state(p, cx),
                };
                (rows, detail)
            }
        };

        let wf_total = self.runtime.workflows_catalog.len();
        let role_total = self.config.routing.roles.len();
        let selected_wf_id_for_export = self
            .runtime
            .selected_workflow
            .clone()
            .filter(|sel| self.runtime.workflows_catalog.iter().any(|w| &w.id == sel))
            .or_else(|| self.runtime.workflows_catalog.first().map(|w| w.id.clone()));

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
                    .child(self.workflow_search_input.clone())
                    .child(segmented_pill_group(
                        p,
                        "wf-submode-group",
                        sub_mode.index(),
                        true,
                        sub_pills,
                    ))
                    .when(sub_mode == WorkflowSubMode::RoleRouting, |col| {
                        col.child(button(
                            "wf-agent-args-entry-btn",
                            p,
                            loc.tr("Agent 全局启动参数", "Agent Global Args"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Sliders),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.open_agent_args_editor(None, cx);
                            }),
                        ))
                    }),
            )
            .child(
                div()
                    .id("wf-left-list-scroll")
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
                                    .child(match sub_mode {
                                        WorkflowSubMode::Pipelines => loc.tr(
                                            "尚未配置任何工作流。点击「新建工作流」或「导入配置」加载。",
                                            "No workflows yet. Click \"New Workflow\" or \"Import\".",
                                        ),
                                        WorkflowSubMode::RoleRouting => loc.tr(
                                            "尚未配置语义路由角色。点击「新增路由角色」创建。",
                                            "No routing roles yet. Click \"Add Role\" to create one.",
                                        ),
                                    }),
                            )
                            .child(match sub_mode {
                                WorkflowSubMode::Pipelines => button(
                                    "wf-rail-add-btn",
                                    p,
                                    loc.tr("新建工作流", "New Workflow"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Small,
                                    Some(IconName::Plus),
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_workflow_editor(None, cx);
                                    }),
                                )
                                .into_any_element(),
                                WorkflowSubMode::RoleRouting => button(
                                    "wf-rail-add-role-btn",
                                    p,
                                    loc.tr("新增路由角色", "Add Role"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Small,
                                    Some(IconName::Plus),
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_routing_role_editor(None, cx);
                                    }),
                                )
                                .into_any_element(),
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
                    .child(
                        div()
                            .text_size(ui_length(11.5))
                            .text_color(p.muted.to_hsla())
                            .child(match loc {
                                UiLocale::ZhCn => {
                                    format!("{wf_total} 条工作流 · {role_total} 个角色")
                                }
                                UiLocale::EnUs => {
                                    format!("{wf_total} workflows · {role_total} roles")
                                }
                            }),
                    )
                    .when(sub_mode == WorkflowSubMode::Pipelines, |bar| {
                        if let Some(wf_id_exp) = selected_wf_id_for_export {
                            bar.child(button(
                                "wf-rail-export-btn",
                                p,
                                loc.tr("导出", "Export"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Follow),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.prompt_export_workflow_toml(&wf_id_exp, cx);
                                }),
                            ))
                        } else {
                            bar.child(button(
                                "wf-rail-import-btn",
                                p,
                                loc.tr("导入", "Import"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Download),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.prompt_import_workflow_toml(cx);
                                }),
                            ))
                        }
                    }),
            );

        div().size_full().flex().child(left_rail).child(
            div()
                .id("wf-detail-scroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .overflow_y_scroll()
                .child(right_detail),
        )
    }

    fn render_workflows_empty_state(&self, p: &ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let sub_mode = self.runtime.workflow_sub_mode;
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(ui_length(12.0))
            .p(ui_length(32.0))
            .child(empty_state(
                p,
                IconName::Flow,
                match sub_mode {
                    WorkflowSubMode::Pipelines => loc.tr(
                        "确定性阶段工作流与跨端分发",
                        "Deterministic Stage DAG Workflows",
                    ),
                    WorkflowSubMode::RoleRouting => loc.tr(
                        "语义角色与多 Agent 降级路由表",
                        "Semantic Roles & Fallback Routing",
                    ),
                },
                match sub_mode {
                    WorkflowSubMode::Pipelines => loc.tr(
                        "可视化编排多阶段工作流并一键编译至各客户端，配置文件在后台自动持久化，支持一键导入与导出。",
                        "Create multi-stage workflows and compile them across AI clients; configurations save automatically and support TOML import/export.",
                    ),
                    WorkflowSubMode::RoleRouting => loc.tr(
                        "创建语义角色（如 fast / design / code / review）并配置候选客户端与模型降级顺序。",
                        "Create semantic routing roles (e.g. fast, design, code, review) and configure fallback candidate ladders.",
                    ),
                },
            ))
            .child(match sub_mode {
                WorkflowSubMode::Pipelines => div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(ui_length(10.0))
                    .child(button(
                        "wf-empty-create-btn",
                        p,
                        loc.tr("新建工作流", "New Workflow"),
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        Some(IconName::Plus),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.open_workflow_editor(None, cx);
                        }),
                    ))
                    .child(button(
                        "wf-empty-import-btn",
                        p,
                        loc.tr("导入工作流", "Import Workflow"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        Some(IconName::Download),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.prompt_import_workflow_toml(cx);
                        }),
                    ))
                    .into_any_element(),
                WorkflowSubMode::RoleRouting => div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(ui_length(10.0))
                    .child(button(
                        "wf-empty-create-role-btn",
                        p,
                        loc.tr("新增路由角色", "Add Routing Role"),
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        Some(IconName::Plus),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.open_routing_role_editor(None, cx);
                        }),
                    ))
                    .into_any_element(),
            })
            .into_any_element()
    }

    fn render_workflow_list_row(
        &self,
        p: &ThemePalette,
        wf: &WorkflowDefinition,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let enabled_cnt = self
            .config
            .workflows
            .get(&wf.id)
            .map(|e| e.agents.len())
            .unwrap_or(0);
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
        let id_owned = wf.id.clone();

        div()
            .id(SharedString::from(format!("wf-row-{}", wf.id)))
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
                this.runtime.selected_workflow = Some(id_owned.clone());
                this.runtime.selected_stage_index = 0;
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
                            .child(status_dot(
                                if enabled_cnt > 0 {
                                    p.success_bright
                                } else {
                                    p.subtle_text
                                },
                                None,
                                false,
                            ))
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
                                    .child(wf.name.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(ui_length(6.0))
                            .py(ui_length(1.5))
                            .rounded(ui_length(4.5))
                            .bg(p.secondary)
                            .text_size(ui_length(10.5))
                            .text_color(p.muted.to_hsla())
                            .child(match loc {
                                UiLocale::ZhCn => {
                                    format!("{} 步 · {} 端", wf.stages.len(), enabled_cnt)
                                }
                                UiLocale::EnUs => {
                                    format!("{} stg · {}", wf.stages.len(), enabled_cnt)
                                }
                            }),
                    ),
            )
            .child(
                div()
                    .pl(ui_length(14.0))
                    .text_size(ui_length(11.3))
                    .text_color(p.muted.to_hsla())
                    .child(ellipsize_single_line(&wf.description, 34)),
            )
            .into_any_element()
    }

    fn render_role_list_row(
        &self,
        p: &ThemePalette,
        role_id: &str,
        rcfg: &RoutingRoleConfig,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let winner = resolve_role_route(
            role_id,
            &self.config.providers,
            &self.config.models,
            &self.config.routing,
            &self.runtime.quota_ledger,
            &self.runtime.agent_inventory,
            Utc::now(),
        )
        .ok();

        let badge = match &winner {
            Some(w) => w.agent.display_name().to_string(),
            None => "-".to_string(),
        };
        let dot_c = match &winner {
            Some(w) if w.fallback_used => p.warning,
            Some(_) => p.success_bright,
            None => p.subtle_text,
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
        let rid_owned = role_id.to_string();

        div()
            .id(SharedString::from(format!("role-row-{role_id}")))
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
                this.runtime.selected_role = Some(rid_owned.clone());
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
                            .child(status_dot(dot_c, None, false))
                            .child(
                                div()
                                    .font_family("monospace")
                                    .text_size(ui_length(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text.to_hsla())
                                    .child(role_id.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(ui_length(6.0))
                            .py(ui_length(1.5))
                            .rounded(ui_length(4.5))
                            .bg(p.secondary)
                            .text_size(ui_length(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(dot_c.to_hsla())
                            .child(badge),
                    ),
            )
            .child(
                div()
                    .pl(ui_length(14.0))
                    .text_size(ui_length(11.3))
                    .text_color(p.muted.to_hsla())
                    .child(ellipsize_single_line(&rcfg.description, 34)),
            )
            .into_any_element()
    }

    fn render_workflow_pipeline_detail(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        wf: &WorkflowDefinition,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let now = Utc::now();
        let eff_prov = &self.config.providers;
        let eff_models = &self.config.models;
        let eff_routing = &self.config.routing;

        // Card 1: Stage Swimlane Pipeline Editor
        let mut stage_cards: Vec<AnyElement> = Vec::new();
        let total_stages = wf.stages.len();
        for (idx, st) in wf.stages.iter().enumerate() {
            let live_route = st.role.as_deref().and_then(|r| {
                resolve_role_route(
                    r,
                    eff_prov,
                    eff_models,
                    eff_routing,
                    &self.runtime.quota_ledger,
                    &self.runtime.agent_inventory,
                    now,
                )
                .ok()
            });

            let route_badge = match (&st.pinned_agent, &st.role, &live_route) {
                (Some(pinned), _, _) => format!("📌 {}", pinned.display_name()),
                (None, Some(r), Some(win)) => match &win.model {
                    Some(m) => format!("{r} → {} · {m}", win.agent.display_name()),
                    None => format!("{r} → {}", win.agent.display_name()),
                },
                (None, Some(r), None) => format!("role: {r}"),
                (None, None, _) => loc
                    .tr("当前宿主交互窗口", "Host Interactive Chat")
                    .to_string(),
            };
            let role_btn_hover_bg = p.hover;
            let role_btn_press_bg = p.hover.mix(p.border_strong, 0.28);

            let mut gate_badges: Vec<AnyElement> = Vec::new();
            if !st.outputs.is_empty() {
                gate_badges.push(
                    div()
                        .px(ui_length(6.5))
                        .py(ui_length(2.0))
                        .rounded(ui_length(4.5))
                        .bg(p.secondary)
                        .font_family("monospace")
                        .text_size(ui_length(10.5))
                        .text_color(p.text.to_hsla())
                        .child(format!("📄 {}", st.outputs.join(", ")))
                        .min_w_0()
                        .max_w_full()
                        .truncate()
                        .into_any_element(),
                );
            }
            let mut check_panel: Option<AnyElement> = None;
            if let Some(cmd) = &st.check_command
                && !cmd.trim().is_empty()
            {
                let trimmed = cmd.trim();
                let retry_hint = check_retry_hint(st.on_fail_goto.as_deref(), st.max_retries, loc);
                if !is_long_check_command(trimmed) {
                    gate_badges.push(
                        div()
                            .min_w_0()
                            .max_w_full()
                            .px(ui_length(6.5))
                            .py(ui_length(2.0))
                            .rounded(ui_length(4.5))
                            .bg(p.warning.alpha(0.10))
                            .border_1()
                            .border_color(p.warning.alpha(0.28).to_hsla())
                            .flex()
                            .items_center()
                            .gap(ui_length(4.5))
                            .child(svg_icon(IconName::Code, 11.5, p.warning).flex_none())
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family("monospace")
                                    .text_size(ui_length(10.5))
                                    .text_color(p.warning.to_hsla())
                                    .child(trimmed.to_string()),
                            )
                            .into_any_element(),
                    );
                    if let Some(hint) = retry_hint {
                        gate_badges.push(
                            div()
                                .flex_none()
                                .px(ui_length(6.0))
                                .py(ui_length(2.0))
                                .rounded(ui_length(4.5))
                                .bg(p.secondary)
                                .text_size(ui_length(10.5))
                                .text_color(p.muted.to_hsla())
                                .child(hint)
                                .into_any_element(),
                        );
                    }
                } else {
                    let check_key = format!("{}:{}", wf.id, st.id);
                    let is_expanded = self.runtime.expanded_workflow_checks.contains(&check_key);
                    let line_count = trimmed.lines().count();
                    let char_count = trimmed.chars().count();
                    let summary = summarize_check_command(trimmed, 80);
                    let meta_label = if line_count > 1 {
                        match loc {
                            UiLocale::ZhCn => format!("校验脚本 · {line_count} 行"),
                            UiLocale::EnUs => format!("Check Script · {line_count} lines"),
                        }
                    } else {
                        match loc {
                            UiLocale::ZhCn => format!("校验命令 · {char_count} 字符"),
                            UiLocale::EnUs => format!("Check Command · {char_count} chars"),
                        }
                    };
                    let check_key_hdr = check_key.clone();
                    let check_key_btn = check_key;
                    let cmd_for_copy = cmd.clone();
                    let cmd_body = cmd.clone();
                    let wf_id_chk = wf.id.clone();

                    check_panel = Some(
                        div()
                            .w_full()
                            .min_w_0()
                            .rounded(ui_length(8.0))
                            .border_1()
                            .border_color(p.border_subtle.to_hsla())
                            .bg(p.console_bg)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .px(ui_length(8.0))
                                    .py(ui_length(3.5))
                                    .bg(p.secondary.alpha(0.55))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(ui_length(8.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "stg-check-hdr-{wf_id_chk}-{idx}"
                                            )))
                                            .flex_1()
                                            .min_w_0()
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(6.5))
                                            .overflow_hidden()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this
                                                    .runtime
                                                    .expanded_workflow_checks
                                                    .remove(&check_key_hdr)
                                                {
                                                    this.runtime
                                                        .expanded_workflow_checks
                                                        .insert(check_key_hdr.clone());
                                                }
                                                cx.notify();
                                            }))
                                            .child(
                                                svg_icon(IconName::Code, 12.0, p.warning)
                                                    .flex_none(),
                                            )
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .px(ui_length(5.5))
                                                    .py(ui_length(1.5))
                                                    .rounded(ui_length(4.0))
                                                    .bg(p.warning.alpha(0.12))
                                                    .text_size(ui_length(10.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.warning.to_hsla())
                                                    .child(meta_label),
                                            )
                                            .when_some(retry_hint, |row, hint| {
                                                row.child(
                                                    div()
                                                        .flex_none()
                                                        .px(ui_length(5.5))
                                                        .py(ui_length(1.5))
                                                        .rounded(ui_length(4.0))
                                                        .bg(p.secondary)
                                                        .text_size(ui_length(10.5))
                                                        .text_color(p.muted.to_hsla())
                                                        .child(hint),
                                                )
                                            })
                                            .when(!is_expanded, |row| {
                                                row.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .font_family("monospace")
                                                        .text_size(ui_length(10.8))
                                                        .text_color(p.muted.to_hsla())
                                                        .child(summary),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .flex()
                                            .items_center()
                                            .gap(ui_length(2.0))
                                            .child(button(
                                                SharedString::from(format!(
                                                    "stg-check-copy-{wf_id_chk}-{idx}"
                                                )),
                                                p,
                                                loc.tr("复制", "Copy"),
                                                ButtonVariant::Ghost,
                                                ButtonSize::Small,
                                                Some(IconName::Copy),
                                                false,
                                                false,
                                                None,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            cmd_for_copy.clone(),
                                                        ),
                                                    );
                                                    let msg = this.ui_prefs.locale.tr(
                                                        "已复制校验命令",
                                                        "Copied check command",
                                                    );
                                                    this.show_toast_toned(msg, ToastTone::Info, cx);
                                                }),
                                            ))
                                            .child(button(
                                                SharedString::from(format!(
                                                    "stg-check-toggle-{wf_id_chk}-{idx}"
                                                )),
                                                p,
                                                if is_expanded {
                                                    loc.tr("收起", "Collapse")
                                                } else {
                                                    loc.tr("展开", "Expand")
                                                },
                                                ButtonVariant::Ghost,
                                                ButtonSize::Small,
                                                Some(if is_expanded {
                                                    IconName::ChevronDown
                                                } else {
                                                    IconName::ChevronRight
                                                }),
                                                false,
                                                false,
                                                None,
                                                cx.listener(move |this, _, _, cx| {
                                                    if !this
                                                        .runtime
                                                        .expanded_workflow_checks
                                                        .remove(&check_key_btn)
                                                    {
                                                        this.runtime
                                                            .expanded_workflow_checks
                                                            .insert(check_key_btn.clone());
                                                    }
                                                    cx.notify();
                                                }),
                                            )),
                                    ),
                            )
                            .when(is_expanded, |panel| {
                                panel.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "stg-check-scroll-{wf_id_chk}-{idx}"
                                        )))
                                        .w_full()
                                        .min_w_0()
                                        .max_h(ui_length(260.0))
                                        .overflow_y_scroll()
                                        .border_t_1()
                                        .border_color(p.border_subtle.to_hsla())
                                        .p(ui_length(10.0))
                                        .font_family("monospace")
                                        .text_size(ui_length(11.0))
                                        .line_height(ui_length(17.5))
                                        .text_color(p.text.alpha(0.90).to_hsla())
                                        .whitespace_normal()
                                        .child(cmd_body),
                                )
                            })
                            .into_any_element(),
                    );
                }
            }

            let wf_id_role = wf.id.clone();
            let wf_id_wt = wf.id.clone();
            let wf_id_up = wf.id.clone();
            let wf_id_dn = wf.id.clone();
            let wf_id_edit_stg = wf.id.clone();
            let wf_id_del_stg = wf.id.clone();
            let wt_on = st.worktree_isolation;

            stage_cards.push(
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .p(ui_length(13.0))
                    .rounded(ui_length(10.0))
                    .bg(p.panel)
                    .border_1()
                    .border_color(p.border_subtle.to_hsla())
                    .flex()
                    .flex_col()
                    .gap(ui_length(8.0))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(ui_length(6.0))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .w(ui_length(22.0))
                                            .h(ui_length(22.0))
                                            .flex_none()
                                            .rounded_full()
                                            .bg(p.accent.alpha(0.16))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(ui_length(11.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.accent.to_hsla())
                                            .child(format!("{}", idx + 1)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(ui_length(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text.to_hsla())
                                            .child(st.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .max_w_full()
                                            .truncate()
                                            .px(ui_length(6.0))
                                            .py(ui_length(1.5))
                                            .rounded(ui_length(4.5))
                                            .bg(p.secondary)
                                            .text_size(ui_length(10.5))
                                            .text_color(p.muted.to_hsla())
                                            .child(st.kind.label_localized(loc)),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(ui_length(5.0))
                                    .child({
                                        let on_click = cx.listener(move |this, _, _, cx| {
                                            this.cycle_stage_role_ui(&wf_id_role, idx, cx);
                                        });
                                        let tooltip = role_route_tooltip(&route_badge, p);
                                        let role_btn_id = SharedString::from(format!(
                                            "stg-role-btn-{}-{idx}",
                                            wf.id
                                        ));
                                        let border_color =
                                            p.border_strong.mix(p.border, 0.45).to_hsla();
                                        let focus_ring = p.accent;
                                        let icon_color = p.text;
                                        let text_color = p.text.to_hsla();
                                        let bg = p.surface;
                                        let radius = ui_length(p.radius_sm + 1.0);
                                        with_focus_visible(move |show_focus| {
                                            div()
                                                .id(role_btn_id)
                                                .tab_index(0)
                                                .max_w_full()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .h(ui_length(30.0))
                                                .px(ui_length(11.0))
                                                .gap(ui_length(6.5))
                                                .rounded(radius)
                                                .border_1()
                                                .border_color(border_color)
                                                .bg(bg)
                                                .flex()
                                                .items_center()
                                                .cursor_pointer()
                                                .when(show_focus, |d| {
                                                    d.focus(move |style| {
                                                        style
                                                            .border_1()
                                                            .border_color(focus_ring.to_hsla())
                                                    })
                                                })
                                                .hover(move |s| s.bg(role_btn_hover_bg))
                                                .active(move |s| s.bg(role_btn_press_bg))
                                                .tooltip(tooltip)
                                                .on_click(on_click)
                                                .child(
                                                    svg_icon(IconName::Flow, 13.5, icon_color)
                                                        .flex_none(),
                                                )
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_size(ui_length(12.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(text_color)
                                                        .child(route_badge.clone()),
                                                )
                                                .into_any_element()
                                        })
                                    })
                                    .when(idx > 0, |r| {
                                        r.child(button(
                                            SharedString::from(format!("stg-up-{}-{idx}", wf.id)),
                                            p,
                                            "↑",
                                            ButtonVariant::Outline,
                                            ButtonSize::Small,
                                            None,
                                            false,
                                            false,
                                            None,
                                            cx.listener(move |this, _, _, cx| {
                                                this.mutate_selected_workflow_stage(
                                                    &wf_id_up,
                                                    move |d| d.stages.swap(idx, idx - 1),
                                                    cx,
                                                );
                                            }),
                                        ))
                                    })
                                    .when(idx + 1 < total_stages, |r| {
                                        r.child(button(
                                            SharedString::from(format!("stg-dn-{}-{idx}", wf.id)),
                                            p,
                                            "↓",
                                            ButtonVariant::Outline,
                                            ButtonSize::Small,
                                            None,
                                            false,
                                            false,
                                            None,
                                            cx.listener(move |this, _, _, cx| {
                                                this.mutate_selected_workflow_stage(
                                                    &wf_id_dn,
                                                    move |d| d.stages.swap(idx, idx + 1),
                                                    cx,
                                                );
                                            }),
                                        ))
                                    })
                                    .child(button(
                                        SharedString::from(format!("stg-edit-{}-{idx}", wf.id)),
                                        p,
                                        loc.tr("编辑", "Edit"),
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        Some(IconName::Edit),
                                        false,
                                        false,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_workflow_stage_editor(
                                                wf_id_edit_stg.clone(),
                                                Some(idx),
                                                cx,
                                            );
                                        }),
                                    ))
                                    .when(total_stages > 1, |r| {
                                        r.child(button(
                                            SharedString::from(format!("stg-del-{}-{idx}", wf.id)),
                                            p,
                                            "",
                                            ButtonVariant::Ghost,
                                            ButtonSize::Small,
                                            Some(IconName::Trash),
                                            false,
                                            false,
                                            None,
                                            cx.listener(move |this, _, _, cx| {
                                                this.mutate_selected_workflow_stage(
                                                    &wf_id_del_stg,
                                                    move |d| {
                                                        if d.stages.len() > 1
                                                            && idx < d.stages.len()
                                                        {
                                                            d.stages.remove(idx);
                                                        }
                                                    },
                                                    cx,
                                                );
                                            }),
                                        ))
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .pl(ui_length(30.0))
                            .text_size(ui_length(12.0))
                            .text_color(p.muted.to_hsla())
                            .child(st.instruction.clone()),
                    )
                    .child(
                        div().w_full().min_w_0().pl(ui_length(30.0)).child(
                            div()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_length(6.0))
                                .children(gate_badges)
                                .when(st.kind == WorkflowStageKind::Task, |row| {
                                    row.child(button(
                                        SharedString::from(format!("stg-wt-{}-{idx}", wf.id)),
                                        p,
                                        if wt_on {
                                            loc.tr("🌿 隔离 Worktree", "🌿 Worktree")
                                        } else {
                                            loc.tr("主工作区", "In-Place")
                                        },
                                        if wt_on {
                                            ButtonVariant::Primary
                                        } else {
                                            ButtonVariant::Outline
                                        },
                                        ButtonSize::Small,
                                        None,
                                        false,
                                        false,
                                        None,
                                        cx.listener(move |this, _, _, cx| {
                                            this.mutate_selected_workflow_stage(
                                                &wf_id_wt,
                                                move |d| {
                                                    if let Some(s) = d.stages.get_mut(idx) {
                                                        s.worktree_isolation = !wt_on;
                                                    }
                                                },
                                                cx,
                                            );
                                        }),
                                    ))
                                }),
                        ),
                    )
                    .when_some(check_panel, |card, panel| {
                        card.child(div().w_full().min_w_0().pl(ui_length(30.0)).child(panel))
                    })
                    .into_any_element(),
            );
        }

        let show_toml = self.runtime.show_workflow_toml_source;
        let toml_preview = toml::to_string_pretty(wf).unwrap_or_default();
        let cli_start = format!(
            "preen flow start {} --slug my-feature --task \"...\" --json",
            wf.id
        );
        let cli_copy = cli_start.clone();
        let wf_id_add_stg = wf.id.clone();
        let wf_id_export = wf.id.clone();
        let wf_id_edit_meta = wf.id.clone();
        let wf_id_del_wf = wf.id.clone();

        let pipeline_card = surface_card(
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
                                                .child(wf.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .px(ui_length(7.0))
                                                .py(ui_length(2.0))
                                                .rounded(ui_length(5.0))
                                                .bg(p.secondary)
                                                .font_family("monospace")
                                                .text_size(ui_length(11.0))
                                                .text_color(p.accent.to_hsla())
                                                .child(format!("/flow-{}", wf.id)),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(ui_length(12.0))
                                        .text_color(p.muted.to_hsla())
                                        .child(wf.description.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_length(6.0))
                                .child(button(
                                    "wf-add-stage-btn",
                                    p,
                                    loc.tr("添加阶段", "Add Stage"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Small,
                                    Some(IconName::Plus),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_workflow_stage_editor(
                                            wf_id_add_stg.clone(),
                                            None,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(button(
                                    "wf-toggle-toml-btn",
                                    p,
                                    if show_toml {
                                        loc.tr("可视化泳道", "Visual Stages")
                                    } else {
                                        loc.tr("查看 TOML", "TOML Source")
                                    },
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Code),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.runtime.show_workflow_toml_source = !show_toml;
                                        cx.notify();
                                    }),
                                ))
                                .child(button(
                                    "wf-export-toml-btn",
                                    p,
                                    loc.tr("导出 TOML", "Export TOML"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Follow),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.prompt_export_workflow_toml(&wf_id_export, cx);
                                    }),
                                ))
                                .child(button(
                                    "wf-copy-start-cli",
                                    p,
                                    loc.tr("复制启动命令", "Copy CLI"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Copy),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            cli_copy.clone(),
                                        ));
                                        this.show_toast_toned(
                                            loc.tr(
                                                "已复制工作流启动命令",
                                                "Copied workflow start command",
                                            ),
                                            ToastTone::Info,
                                            cx,
                                        );
                                    }),
                                ))
                                .child(button(
                                    "wf-edit-meta-btn",
                                    p,
                                    loc.tr("编辑", "Edit"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Edit),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_workflow_editor(
                                            Some(wf_id_edit_meta.clone()),
                                            cx,
                                        );
                                    }),
                                ))
                                .child(button(
                                    "wf-delete-btn",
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
                                            Some(ActiveModal::ConfirmDeleteWorkflow {
                                                workflow_id: wf_id_del_wf.clone(),
                                            });
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
                .child(if show_toml {
                    div()
                        .w_full()
                        .p(ui_length(12.0))
                        .rounded(ui_length(9.0))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.border_subtle.to_hsla())
                        .font_family("monospace")
                        .text_size(ui_length(11.3))
                        .text_color(p.text.to_hsla())
                        .child(toml_preview)
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(ui_length(8.0))
                        .children(stage_cards)
                        .into_any_element()
                }),
        );

        // Card 2: Sidecar Protocol Cross-Client Trigger Matrix

        let enabled_set = self
            .config
            .workflows
            .get(&wf.id)
            .map(|e| e.agents.clone())
            .unwrap_or_default();
        let detected_set = self.detected_agent_set();

        let mut target_agents: Vec<AgentId> = AgentId::ALL
            .into_iter()
            .filter(|a| !matches!(a, AgentId::ClaudeDesktop | AgentId::Zed))
            .collect();
        target_agents.sort_by_key(|a| !detected_set.contains(a));

        let mut client_tiles: Vec<AnyElement> = Vec::new();
        for agent in target_agents {
            if !self.runtime.show_undetected_agents
                && !detected_set.contains(&agent)
                && !enabled_set.contains(&agent)
            {
                continue;
            }
            let is_on = enabled_set.contains(&agent);
            let format_hint = workflow_target_format_label(agent);
            let wf_id_toggle = wf.id.clone();

            client_tiles.push(
                ergonomic_switch_tile(
                    p,
                    SharedString::from(format!("wf-client-tile-{}-{agent}", wf.id)),
                    is_on,
                    false,
                    agent.display_name().to_string(),
                    format_hint.to_string(),
                    None,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_workflow_on_agent_ui(&wf_id_toggle, agent, !is_on, cx);
                    }),
                )
                .into_any_element(),
            );
        }

        let wf_id_all = wf.id.clone();
        let compiler_card = surface_card(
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
                        .items_center()
                        .justify_between()
                        .gap(ui_length(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_length(8.0))
                                .child(svg_icon(IconName::Sliders, 15.0, p.accent))
                                .child(
                                    div()
                                        .text_size(ui_length(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text.to_hsla())
                                        .child(loc.tr(
                                            "跨客户端 Sidecar Protocol 触发器分发",
                                            "Sidecar Protocol Cross-Client Triggers",
                                        )),
                                ),
                        )
                        .child(button(
                            "wf-enable-all-detected",
                            p,
                            loc.tr("分发至已检出客户端", "Compile to Detected"),
                            ButtonVariant::Primary,
                            ButtonSize::Small,
                            Some(IconName::Flow),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.enable_workflow_on_all_detected_ui(&wf_id_all, cx);
                            }),
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .grid()
                        .grid_cols(layout.matrix_columns() as u16)
                        .gap(ui_length(10.0))
                        .children(client_tiles),
                ),
        );

        div()
            .w_full()
            .py(ui_length(22.0))
            .px(ui_length(layout.detail_padding()))
            .flex()
            .flex_col()
            .gap(ui_length(16.0))
            .child(pipeline_card)
            .child(compiler_card)
    }

    fn render_role_routing_detail(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        role_id: &str,
        rcfg: &RoutingRoleConfig,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let winner = resolve_role_route(
            role_id,
            &self.config.providers,
            &self.config.models,
            &self.config.routing,
            &self.runtime.quota_ledger,
            &self.runtime.agent_inventory,
            Utc::now(),
        )
        .ok();

        let cli_pick = format!("preen route pick --role {role_id} --json");
        let cli_copy = cli_pick.clone();
        let rid_edit = role_id.to_string();
        let rid_del = role_id.to_string();
        let rid_add_cand = role_id.to_string();

        let winner_card = surface_card(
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
                        .items_start()
                        .justify_between()
                        .gap(ui_length(10.0))
                        .child(
                            div()
                                .flex_1()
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
                                                .font_family("monospace")
                                                .text_size(ui_length(17.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.text.to_hsla())
                                                .child(format!("role: {role_id}")),
                                        )
                                        .when(!rcfg.match_intents.is_empty(), |row| {
                                            row.child(
                                                div()
                                                    .px(ui_length(7.0))
                                                    .py(ui_length(2.0))
                                                    .rounded(ui_length(5.0))
                                                    .bg(p.secondary)
                                                    .text_size(ui_length(11.0))
                                                    .text_color(p.muted.to_hsla())
                                                    .child(rcfg.match_intents.join(" · ")),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(ui_length(12.0))
                                        .text_color(p.muted.to_hsla())
                                        .child(rcfg.description.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(ui_length(6.0))
                                .child(button(
                                    "role-sync-global-skill-btn",
                                    p,
                                    loc.tr("同步全局路由 Skill", "Sync Routing Skill"),
                                    ButtonVariant::Primary,
                                    ButtonSize::Small,
                                    Some(IconName::Refresh),
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        match sync_global_routing_policy_skill(
                                            &this.paths,
                                            &this.config.routing,
                                        ) {
                                            Ok(path) => {
                                                let paths = this.paths.clone();
                                                if let Ok((_, fresh_cfg, fresh_led)) =
                                                    with_locked_registry_and_ledger(
                                                        &paths,
                                                        |cfg, _| {
                                                            cfg.skills
                                                                .entry("preen-routing-policy".into())
                                                                .or_insert_with(|| {
                                                                    crate::core::model::SkillEntry {
                                                                        source: crate::core::model::SkillSource::Local {
                                                                            path: "skills/preen-routing-policy".into(),
                                                                        },
                                                                        agents: std::collections::BTreeSet::new(),
                                                                        universal: true,
                                                                        tags: vec!["preen".into(), "routing".into()],
                                                                        description: Some(
                                                                            "Deterministic multi-agent & model routing rules managed by Preen.".into(),
                                                                        ),
                                                                    }
                                                                });
                                                            Ok(())
                                                        },
                                                    )
                                                {
                                                    this.config = fresh_cfg;
                                                    this.ledger = fresh_led;
                                                }
                                                this.rebuild_local_caches();
                                                let loc = this.ui_prefs.locale;
                                                this.show_toast_toned(
                                                    match loc {
                                                        UiLocale::ZhCn => format!(
                                                            "已更新全局路由守则：{}",
                                                            this.paths.shorten_home(&path)
                                                        ),
                                                        UiLocale::EnUs => format!(
                                                            "Synced routing skill: {}",
                                                            this.paths.shorten_home(&path)
                                                        ),
                                                    },
                                                    ToastTone::Success,
                                                    cx,
                                                );
                                            }
                                            Err(e) => this.show_toast_toned(
                                                e.to_string(),
                                                ToastTone::Error,
                                                cx,
                                            ),
                                        }
                                    }),
                                ))
                                .child(button(
                                    "role-agent-args-btn",
                                    p,
                                    loc.tr("全局参数", "Global Args"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Sliders),
                                    false,
                                    false,
                                    None,
                                    cx.listener(|this, _, _, cx| {
                                        this.open_agent_args_editor(None, cx);
                                    }),
                                ))
                                .child(button(
                                    "role-edit-btn",
                                    p,
                                    loc.tr("编辑", "Edit"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Edit),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.open_routing_role_editor(Some(rid_edit.clone()), cx);
                                    }),
                                ))
                                .child(button(
                                    "role-delete-btn",
                                    p,
                                    loc.tr("移除", "Remove"),
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    Some(IconName::Trash),
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.remove_routing_role_ui(&rid_del, cx);
                                    }),
                                )),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .p(ui_length(12.0))
                        .rounded(ui_length(9.0))
                        .bg(p.panel)
                        .border_1()
                        .border_color(p.accent.alpha(0.45).to_hsla())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(ui_length(10.0))
                        .child(match &winner {
                            Some(w) => div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(ui_length(3.0))
                                .child(
                                    div()
                                        .text_size(ui_length(13.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.text.to_hsla())
                                        .child(format!(
                                            "★ {} · {}",
                                            w.agent.display_name(),
                                            w.model.as_deref().unwrap_or("default model")
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(ui_length(11.5))
                                        .text_color(p.muted.to_hsla())
                                        .child(format!(
                                            "{} (Score {})",
                                            w.reason, w.effective_score
                                        )),
                                )
                                .into_any_element(),
                            None => div()
                                .text_size(ui_length(12.5))
                                .text_color(p.warning.to_hsla())
                                .child(loc.tr(
                                    "当前角色无本机已安装且未冷却的可用候选",
                                    "No installed, non-cooled candidate currently available",
                                ))
                                .into_any_element(),
                        })
                        .child(button(
                            "role-copy-pick-cli",
                            p,
                            loc.tr("复制查询命令", "Copy CLI"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Copy),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(cli_copy.clone()));
                                this.show_toast_toned(
                                    loc.tr("已复制路由查询命令", "Copied route pick CLI command"),
                                    ToastTone::Info,
                                    cx,
                                );
                            }),
                        )),
                ),
        );

        let mut cand_rows: Vec<AnyElement> = Vec::new();
        let cand_len = rcfg.candidates.len();
        for (idx, cand) in rcfg.candidates.iter().enumerate() {
            let rid_up = role_id.to_string();
            let rid_dn = role_id.to_string();
            let rid_rm = role_id.to_string();
            let is_live_winner = winner
                .as_ref()
                .is_some_and(|w| w.agent == cand.agent && w.model == cand.model);

            cand_rows.push(
                div()
                    .w_full()
                    .px(ui_length(12.0))
                    .py(ui_length(10.0))
                    .rounded(ui_length(9.0))
                    .bg(p.panel)
                    .border_1()
                    .border_color(if is_live_winner {
                        p.success_bright.alpha(0.55).to_hsla()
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
                            .items_center()
                            .gap(ui_length(9.0))
                            .child(
                                div()
                                    .px(ui_length(6.0))
                                    .py(ui_length(1.5))
                                    .rounded(ui_length(4.5))
                                    .bg(p.secondary)
                                    .font_family("monospace")
                                    .text_size(ui_length(11.0))
                                    .text_color(p.muted.to_hsla())
                                    .child(format!("#{}", idx + 1)),
                            )
                            .child(
                                div()
                                    .text_size(ui_length(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text.to_hsla())
                                    .child(cand.agent.display_name()),
                            )
                            .when_some(cand.model.clone(), |row, m| {
                                row.child(
                                    div()
                                        .font_family("monospace")
                                        .text_size(ui_length(11.5))
                                        .text_color(p.accent.to_hsla())
                                        .child(m),
                                )
                            })
                            .when(is_live_winner, |row| {
                                row.child(
                                    div()
                                        .px(ui_length(6.0))
                                        .py(ui_length(1.5))
                                        .rounded(ui_length(4.5))
                                        .bg(p.success_bright.alpha(0.16))
                                        .text_size(ui_length(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.success_bright.to_hsla())
                                        .child(loc.tr("当前胜出", "Live Winner")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(ui_length(4.0))
                            .when(idx > 0, |r| {
                                r.child(button(
                                    SharedString::from(format!("cand-up-{role_id}-{idx}")),
                                    p,
                                    "↑",
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    None,
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.move_role_candidate_ui(&rid_up, idx, -1, cx);
                                    }),
                                ))
                            })
                            .when(idx + 1 < cand_len, |r| {
                                r.child(button(
                                    SharedString::from(format!("cand-dn-{role_id}-{idx}")),
                                    p,
                                    "↓",
                                    ButtonVariant::Outline,
                                    ButtonSize::Small,
                                    None,
                                    false,
                                    false,
                                    None,
                                    cx.listener(move |this, _, _, cx| {
                                        this.move_role_candidate_ui(&rid_dn, idx, 1, cx);
                                    }),
                                ))
                            })
                            .child(button(
                                SharedString::from(format!("cand-rm-{role_id}-{idx}")),
                                p,
                                "",
                                ButtonVariant::Ghost,
                                ButtonSize::Small,
                                Some(IconName::Trash),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.remove_role_candidate_ui(&rid_rm, idx, cx);
                                }),
                            )),
                    )
                    .into_any_element(),
            );
        }

        let ladder_card = surface_card(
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
                                .text_size(ui_length(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text.to_hsla())
                                .child(loc.tr(
                                    "候选降级梯队（未安装或处于 429 冷却时自动顺延下一顺位）",
                                    "Priority Fallback Ladder (Auto-Skips Uninstalled or Cooled Candidates)",
                                )),
                        )
                        .child(button(
                            "role-add-cand-btn",
                            p,
                            loc.tr("添加候选规则", "Add Candidate"),
                            ButtonVariant::Primary,
                            ButtonSize::Small,
                            Some(IconName::Plus),
                            false,
                            false,
                            None,
                            cx.listener(move |this, _, _, cx| {
                                this.open_role_candidate_editor(rid_add_cand.clone(), cx);
                            }),
                        )),
                )
                .child(if cand_rows.is_empty() {
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.subtle_text.to_hsla())
                        .child(loc.tr(
                            "当前角色尚未配置显式候选梯队（将根据已登记模型的角色标签与权重自动选路，也可点击「添加候选规则」指定固定优先顺序）。",
                            "No explicit candidate rules configured yet. Dynamic model scoring applies, or click \"Add Candidate\" to define an ordered ladder.",
                        ))
                        .into_any_element()
                } else {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(ui_length(8.0))
                        .children(cand_rows)
                        .into_any_element()
                }),
        );

        div()
            .w_full()
            .py(ui_length(22.0))
            .px(ui_length(layout.detail_padding()))
            .flex()
            .flex_col()
            .gap(ui_length(16.0))
            .child(winner_card)
            .child(ladder_card)
    }
}

struct RoleRouteTooltip {
    text: SharedString,
    bg: Color,
    border: Color,
    fg: Color,
}

impl Render for RoleRouteTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().pt(ui_length(10.0)).pl(ui_length(6.0)).child(
            div()
                .max_w(ui_length(320.0))
                .px(ui_length(10.0))
                .py(ui_length(5.0))
                .rounded(ui_length(8.0))
                .border_1()
                .border_color(self.border.to_hsla())
                .bg(self.bg)
                .shadow_md()
                .text_size(ui_length(11.5))
                .text_color(self.fg.to_hsla())
                .whitespace_normal()
                .child(self.text.clone()),
        )
    }
}

fn role_route_tooltip(
    text: &str,
    p: &ThemePalette,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let text: SharedString = wrap_tooltip_text(text, 30).into();
    let (bg, border, fg) = (p.tooltip, p.border_strong, p.tooltip_foreground);
    move |_window, cx| {
        let text = text.clone();
        cx.new(move |_| RoleRouteTooltip {
            text,
            bg,
            border,
            fg,
        })
        .into()
    }
}

fn wrap_tooltip_text(text: &str, max_units: usize) -> String {
    let max_units = max_units.max(1);
    let units_of = |s: &str| {
        s.chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum::<usize>()
    };
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for ch in paragraph.chars() {
            let w = if ch.is_ascii() { 1 } else { 2 };
            if units_of(&line) + w > max_units && !line.is_empty() {
                if let Some(pos) = line.rfind(' ').filter(|&pos| pos > 0) {
                    let tail = line[pos + 1..].to_owned();
                    lines.push(line[..pos].to_owned());
                    line = tail;
                } else {
                    lines.push(std::mem::take(&mut line));
                }
            }
            line.push(ch);
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn is_long_check_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    trimmed.lines().count() > 1 || trimmed.chars().count() > 80
}

fn summarize_check_command(cmd: &str, max_chars: usize) -> String {
    let trimmed = cmd.trim();
    let line_count = trimmed.lines().count();
    let first_non_empty = trimmed
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let normalized = first_non_empty
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let max_chars = max_chars.max(1);
    let char_count = normalized.chars().count();
    if char_count > max_chars {
        let mut out: String = normalized.chars().take(max_chars).collect();
        out.push('…');
        out
    } else if line_count > 1 {
        format!("{normalized} …")
    } else {
        normalized
    }
}

fn check_retry_hint(on_fail_goto: Option<&str>, max_retries: u8, loc: UiLocale) -> Option<String> {
    let target = on_fail_goto.map(str::trim).filter(|s| !s.is_empty())?;
    Some(match loc {
        UiLocale::ZhCn => format!("失败回跳 {target} · ≤{max_retries}次"),
        UiLocale::EnUs => format!("On fail → {target} · ≤{max_retries}x"),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        check_retry_hint, is_long_check_command, summarize_check_command, wrap_tooltip_text,
    };
    use crate::gui::state::UiLocale;

    #[test]
    fn check_command_helpers_classify_and_summarize() {
        assert!(!is_long_check_command(
            "sh -n .preen/flow/{{slug}}/verify.sh"
        ));
        assert!(is_long_check_command("echo a\necho b"));
        assert!(is_long_check_command(&"x".repeat(81)));
        assert!(!is_long_check_command(&"x".repeat(80)));

        let multi = "\n  cd   .preen/flow/{{slug}}   &&  bun -e 'ok(true)'\nconst a = 1;";
        assert_eq!(
            summarize_check_command(multi, 80),
            "cd .preen/flow/{{slug}} && bun -e 'ok(true)' …"
        );

        let zh = "测试脚本长标题内容".repeat(5);
        let zh_sum = summarize_check_command(&zh, 10);
        assert_eq!(zh_sum.chars().count(), 11);
        assert!(zh_sum.ends_with('…'));

        assert_eq!(check_retry_hint(None, 2, UiLocale::ZhCn), None);
        assert_eq!(check_retry_hint(Some("   "), 2, UiLocale::EnUs), None);
        let zh_hint = check_retry_hint(Some("guide"), 2, UiLocale::ZhCn).unwrap();
        assert_eq!(zh_hint, "失败回跳 guide · ≤2次");
        assert!(!zh_hint.contains('`'));
        let en_hint = check_retry_hint(Some("guide"), 3, UiLocale::EnUs).unwrap();
        assert_eq!(en_hint, "On fail → guide · ≤3x");
        assert!(!en_hint.contains('`'));
    }

    #[test]
    fn wrap_tooltip_text_breaks_long_runs_and_keeps_short_text() {
        let long_w = format!("role: {}", "W".repeat(80));
        let wrapped = wrap_tooltip_text(&long_w, 30);
        assert_eq!(
            wrapped
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
            long_w
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        );
        assert!(wrapped.lines().count() >= 3);
        assert!(wrapped.lines().all(|l| {
            l.chars()
                .map(|c| if c.is_ascii() { 1 } else { 2 })
                .sum::<usize>()
                <= 30
        }));

        let short = "role: frontend → Codex";
        assert_eq!(wrap_tooltip_text(short, 30), short);

        let zh = "前端角色路由约束说明".repeat(4);
        let wrapped_zh = wrap_tooltip_text(&zh, 20);
        assert_eq!(wrapped_zh.replace('\n', ""), zh);
        assert!(wrapped_zh.lines().all(|l| {
            l.chars()
                .map(|c| if c.is_ascii() { 1 } else { 2 })
                .sum::<usize>()
                <= 20
        }));
    }
}
