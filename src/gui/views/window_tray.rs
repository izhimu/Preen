//! Window close-to-tray lifecycle, geometry/view-state resumption (`WindowResume`), and bilingual
//! first-time close confirmation prompt (`ClosePrompt`) integrated with Preen's resident tray.
//!
//! Expected Wave B fields on `PreenAppView`:
//! - `hidden_window: std::sync::mpsc::Sender<WindowResume>`
//! - `tray_controller: crate::gui::tray::TrayController`
//! - `command_hub: crate::gui::tray::DesktopCommandHub`
//! - `close_prompt: Option<ClosePrompt>`
//! - `last_close_prompt_unavailable: std::cell::Cell<bool>`
//! - `command_listener_task: Option<gpui::Task<()>>`
//! - `drift_watch_task: Option<gpui::Task<()>>`
//! - `update_check_task: Option<gpui::Task<()>>`

use std::{collections::BTreeMap, rc::Rc, sync::mpsc::Sender, time::Duration};

use futures_lite::future::race;
use gpui::{
    App, ClickEvent, Context, Corners, FocusHandle, FontWeight, IntoElement, MouseButton, Pixels,
    SharedString, Task, Window, WindowBounds, div, prelude::*,
};
use perch_ui::{
    IconName, ThemePalette,
    components::{ButtonSize, ButtonVariant, apply_stateful_corners, button, button_with_spinner},
    icons::svg_icon,
    motion::{
        DURATION_FAST, DURATION_STANDARD, animated_collapse, animated_presence, lerp_px,
        with_focus_visible,
    },
    ui_length,
};

use crate::{
    core::{agent_manager::ManagedAgentId, model::McpProbeReport},
    gui::{
        state::{
            AgentFilter, AgentInventoryFilter, CloseAction, McpListFilter, PrimaryView,
            ProviderListFilter, SkillListFilter, SkillSourceFilter, ToastTone, UiLocale,
            WorkflowSubMode,
        },
        tray::{DesktopCommandHub, TrayController},
        views::PreenAppView,
    },
    platform::PreenPaths,
    update::Updater,
};

/// Bundle of startup dependencies passed from `gui::mod` into `PreenAppView::new`.
pub struct AppWindowLaunchArgs {
    pub paths: PreenPaths,
    pub hidden_window: Sender<WindowResume>,
    pub tray_controller: TrayController,
    pub command_hub: DesktopCommandHub,
    pub resume: Option<WindowResume>,
}

/// In-flight state for the close-to-tray / quit confirmation overlay and async tray probe.
pub(super) struct ClosePrompt {
    pub(super) focus: FocusHandle,
    pub(super) previous_focus: Option<FocusHandle>,
    pub(super) registration: Option<Task<()>>,
    pub(super) tray_unavailable: bool,
    pub(super) visible: bool,
    pub(super) remember_choice: bool,
}

/// Snapshot preserved across hide-to-tray -> reopen cycles (especially on Linux & Windows where
/// GPUI exits `Application::run` while the main window is hidden).
pub struct WindowResume {
    pub bounds: WindowBounds,
    pub active_view: PrimaryView,
    pub selected_skill: Option<String>,
    pub selected_external_skill: Option<String>,
    pub selected_mcp: Option<String>,
    pub selected_managed_agent: Option<ManagedAgentId>,
    pub agent_inventory_filter: AgentInventoryFilter,
    pub agent_show_uninstalled: bool,
    pub selected_provider: Option<String>,
    pub provider_filter: ProviderListFilter,
    pub workflow_sub_mode: WorkflowSubMode,
    pub selected_workflow: Option<String>,
    pub selected_role: Option<String>,
    pub selected_stage_index: usize,
    pub show_workflow_toml_source: bool,
    pub skill_filter: SkillListFilter,
    pub skill_source_filter: SkillSourceFilter,
    pub skill_agent_filter: AgentFilter,
    pub mcp_filter: McpListFilter,
    pub mcp_agent_filter: AgentFilter,
    pub probe_reports: BTreeMap<String, McpProbeReport>,
    pub show_undetected_agents: bool,
    pub expand_skill_md: bool,
    pub updater: Updater,
    pub pending_toast: Option<(String, ToastTone)>,
}

impl PreenAppView {
    /// Applies saved view/filter/updater state from a previous hide-to-tray session and returns
    /// any pending toast for the caller to display after initialization.
    pub(super) fn restore_from_resume(
        &mut self,
        resume: WindowResume,
    ) -> Option<(String, ToastTone)> {
        self.active_view = resume.active_view;
        self.runtime.selected_skill = resume.selected_skill;
        self.runtime.selected_external_skill = resume.selected_external_skill;
        self.runtime.selected_mcp = resume.selected_mcp;
        if resume.selected_managed_agent.is_some() {
            self.runtime.selected_managed_agent = resume.selected_managed_agent;
        }
        self.runtime.agent_inventory_filter = resume.agent_inventory_filter;
        self.runtime.agent_show_uninstalled = resume.agent_show_uninstalled;
        if resume.selected_provider.is_some() {
            self.runtime.selected_provider = resume.selected_provider;
        }
        self.runtime.provider_filter = resume.provider_filter;
        self.runtime.workflow_sub_mode = resume.workflow_sub_mode;
        if resume.selected_workflow.is_some() {
            self.runtime.selected_workflow = resume.selected_workflow;
        }
        if resume.selected_role.is_some() {
            self.runtime.selected_role = resume.selected_role;
        }
        self.runtime.selected_stage_index = resume.selected_stage_index;
        self.runtime.show_workflow_toml_source = resume.show_workflow_toml_source;
        self.runtime.skill_filter = resume.skill_filter;
        self.runtime.skill_source_filter = resume.skill_source_filter;
        self.runtime.skill_agent_filter = resume.skill_agent_filter;
        self.runtime.mcp_filter = resume.mcp_filter;
        self.runtime.mcp_agent_filter = resume.mcp_agent_filter;
        self.runtime.probe_reports = resume.probe_reports;
        self.runtime.show_undetected_agents = resume.show_undetected_agents;
        self.runtime.expand_skill_md = resume.expand_skill_md;
        self.updater = resume.updater;
        resume.pending_toast
    }

    /// Intercepts OS window close events (`×`, Alt+F4, `Cmd+W`) so they route through the same
    /// `CloseAction` / tray lifecycle as the custom CSD close button.
    pub(super) fn register_close_handler(window: &Window, cx: &Context<Self>) {
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let Some(view) = view.upgrade() else {
                return true;
            };
            window.defer(cx, move |window, cx| {
                view.update(cx, |view, cx| view.request_window_close(window, cx));
            });
            false
        });
    }

    #[inline]
    pub(super) fn has_visible_close_prompt(&self) -> bool {
        self.close_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.visible)
    }

    /// Persists non-maximized window dimensions into `ui_prefs` prior to hiding or quitting.
    pub(super) fn sync_window_dimensions(&mut self, window: &Window) {
        if window.is_maximized() || window.is_fullscreen() {
            return;
        }
        let sz = window.viewport_size();
        let w = f32::from(sz.width).round() as u32;
        let h = f32::from(sz.height).round() as u32;
        if w >= 820 && h >= 560 {
            self.ui_prefs.window_width = w.clamp(820, 3840);
            self.ui_prefs.window_height = h.clamp(560, 2400);
        }
    }

    /// Cancels all window-scoped background tasks and throttled animation refreshes before
    /// hiding or closing so no timers leak across hide-to-tray cycles.
    pub(super) fn cancel_window_tasks(&mut self, window: &Window, cx: &App) {
        self.command_hub.notify_window_closing();
        self.command_listener_task = None;
        self.drift_watch_task = None;
        self.update_check_task = None;
        perch_ui::motion::cancel_throttled_refreshes_for_window(window, cx);
    }

    /// Handles a user-initiated window close (`✕` button or OS window close) according to
    /// `ui_prefs.close_action` (`Ask` | `MinimizeToTray` | `Quit`).
    pub(super) fn request_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_prompt.is_some() {
            return;
        }
        self.sync_window_dimensions(window);

        match self.ui_prefs.close_action {
            CloseAction::Quit => {
                self.quit_desktop(window, cx);
            }
            CloseAction::MinimizeToTray => {
                self.close_prompt = Some(ClosePrompt {
                    focus: cx.focus_handle(),
                    previous_focus: window.focused(cx),
                    registration: None,
                    tray_unavailable: false,
                    visible: false,
                    remember_choice: true,
                });
                self.close_to_tray(window, cx);
            }
            CloseAction::Ask => {
                let prompt = ClosePrompt {
                    focus: cx.focus_handle(),
                    previous_focus: window.focused(cx),
                    registration: None,
                    tray_unavailable: false,
                    visible: true,
                    remember_choice: false,
                };
                window.focus(&prompt.focus, cx);
                self.close_prompt = Some(prompt);
                cx.notify();
            }
        }
    }

    /// Hides the window directly to the resident tray (used by the tray menu's "Hide to Tray"
    /// action without altering the persisted `close_action` preference).
    pub(super) fn hide_to_tray_directly(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_prompt.is_some() {
            return;
        }
        self.sync_window_dimensions(window);
        self.close_prompt = Some(ClosePrompt {
            focus: cx.focus_handle(),
            previous_focus: window.focused(cx),
            registration: None,
            tray_unavailable: false,
            visible: false,
            remember_choice: false,
        });
        self.close_to_tray(window, cx);
    }

    /// Unconditionally exits the desktop application (tray Quit, `Ctrl+Q`/`⌘Q`, close prompt
    /// Quit, `CloseAction::Quit`, or self-update restart handoff).
    pub(super) fn quit_desktop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_window_dimensions(window);
        let remember = self
            .close_prompt
            .take()
            .is_some_and(|prompt| prompt.remember_choice && prompt.visible);
        if remember {
            self.ui_prefs.close_action = CloseAction::Quit;
        }
        let _ = self.ui_prefs.save(&self.paths);
        self.tray_controller.set_window_visible(false);
        self.command_hub.request_quit();
        self.cancel_window_tasks(window, cx);
        window.remove_window();
        #[cfg(target_os = "macos")]
        cx.quit();
    }

    /// Dismisses the close confirmation modal and restores prior keyboard focus.
    pub(super) fn cancel_close_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prompt) = self.close_prompt.take() {
            if prompt.visible {
                window.focus(
                    prompt.previous_focus.as_ref().unwrap_or(&self.root_focus),
                    cx,
                );
            }
            cx.notify();
        }
    }

    fn finish_hide_to_resident_tray(
        &mut self,
        remember_choice: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_window_dimensions(window);
        if remember_choice && self.ui_prefs.close_action == CloseAction::Ask {
            self.ui_prefs.close_action = CloseAction::MinimizeToTray;
        }
        let _ = self.ui_prefs.save(&self.paths);
        self.close_prompt = None;
        self.tray_controller.set_window_visible(false);
        self.send_window_resume(window);
        self.cancel_window_tasks(window, cx);
        window.remove_window();
    }

    /// Hides the window to the resident system tray, retrying Linux D-Bus `StatusNotifierWatcher`
    /// registration for up to 2 seconds if the desktop tray was not yet online.
    pub(super) fn close_to_tray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self.close_prompt.as_mut() else {
            return;
        };
        let remember_choice = prompt.remember_choice;

        // Fast path: resident system tray is already online.
        if self.tray_controller.is_available() {
            self.finish_hide_to_resident_tray(remember_choice, window, cx);
            return;
        }

        if prompt.registration.is_some() {
            return;
        }
        prompt.tray_unavailable = false;
        let controller = self.tray_controller.clone();
        let timeout = cx.background_executor().timer(Duration::from_secs(2));
        prompt.registration = Some(cx.spawn_in(window, async move |view, cx| {
            let ok = race(controller.ensure_registered(), async move {
                timeout.await;
                false
            })
            .await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |view, cx| {
                    let Some(prompt) = view.close_prompt.as_mut() else {
                        return;
                    };
                    let remember = prompt.remember_choice;
                    let _completed = prompt.registration.take();
                    if ok {
                        view.finish_hide_to_resident_tray(remember, window, cx);
                    } else if cfg!(not(target_os = "linux")) {
                        // Fallback if OS tray creation failed: minimize instead of stranding the window.
                        if remember && view.ui_prefs.close_action == CloseAction::Ask {
                            view.ui_prefs.close_action = CloseAction::MinimizeToTray;
                            let _ = view.ui_prefs.save(&view.paths);
                        }
                        view.cancel_close_prompt(window, cx);
                        window.minimize_window();
                    } else {
                        prompt.tray_unavailable = true;
                        if !prompt.visible {
                            prompt.visible = true;
                            prompt.remember_choice = false;
                            prompt.previous_focus = window.focused(cx);
                            window.focus(&prompt.focus, cx);
                        }
                        cx.notify();
                    }
                });
            });
        }));
        cx.notify();
    }

    fn send_window_resume(&self, window: &Window) {
        let _ = self.hidden_window.send(WindowResume {
            bounds: window.window_bounds(),
            active_view: self.active_view,
            selected_skill: self.runtime.selected_skill.clone(),
            selected_external_skill: self.runtime.selected_external_skill.clone(),
            selected_mcp: self.runtime.selected_mcp.clone(),
            selected_managed_agent: self.runtime.selected_managed_agent,
            agent_inventory_filter: self.runtime.agent_inventory_filter,
            agent_show_uninstalled: self.runtime.agent_show_uninstalled,
            selected_provider: self.runtime.selected_provider.clone(),
            provider_filter: self.runtime.provider_filter,
            workflow_sub_mode: self.runtime.workflow_sub_mode,
            selected_workflow: self.runtime.selected_workflow.clone(),
            selected_role: self.runtime.selected_role.clone(),
            selected_stage_index: self.runtime.selected_stage_index,
            show_workflow_toml_source: self.runtime.show_workflow_toml_source,
            skill_filter: self.runtime.skill_filter,
            skill_source_filter: self.runtime.skill_source_filter,
            skill_agent_filter: self.runtime.skill_agent_filter,
            mcp_filter: self.runtime.mcp_filter,
            mcp_agent_filter: self.runtime.mcp_agent_filter,
            probe_reports: self.runtime.probe_reports.clone(),
            show_undetected_agents: self.runtime.show_undetected_agents,
            expand_skill_md: self.runtime.expand_skill_md,
            updater: self.updater.clone(),
            pending_toast: None,
        });
    }

    /// Renders the animated, bilingual close-to-tray / quit confirmation overlay.
    pub(super) fn render_close_prompt(
        &self,
        p: &ThemePalette,
        inner_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = *p;
        let loc = self.ui_prefs.locale;
        let open = self.has_visible_close_prompt();
        if let Some(prompt) = &self.close_prompt {
            self.last_close_prompt_unavailable
                .set(prompt.tray_unavailable);
        }
        let tray_unavailable = self.close_prompt.as_ref().map_or_else(
            || self.last_close_prompt_unavailable.get(),
            |prompt| prompt.tray_unavailable,
        );
        let connecting = self
            .close_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.registration.is_some());
        let focus = self
            .close_prompt
            .as_ref()
            .map(|prompt| prompt.focus.clone());
        let remember_choice = self
            .close_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.remember_choice);
        let tray_supported = self.tray_controller.is_available() || cfg!(target_os = "linux");

        let on_tray = Rc::new(cx.listener(|this, _, window, cx| this.close_to_tray(window, cx)));
        let on_quit = Rc::new(cx.listener(|this, _, window, cx| this.quit_desktop(window, cx)));
        let on_cancel =
            Rc::new(cx.listener(|this, _, window, cx| this.cancel_close_prompt(window, cx)));
        let on_remember = Rc::new(cx.listener(|this, _: &ClickEvent, _, cx| {
            if let Some(prompt) = &mut this.close_prompt {
                prompt.remember_choice = !prompt.remember_choice;
                cx.notify();
            }
        }));

        animated_presence(
            "preen-close-prompt-presence",
            open,
            DURATION_STANDARD,
            DURATION_FAST,
            move |progress, is_open| {
                let on_tray = Rc::clone(&on_tray);
                let on_quit = Rc::clone(&on_quit);
                let on_cancel_backdrop = Rc::clone(&on_cancel);
                let on_cancel_btn = Rc::clone(&on_cancel);
                let on_remember = Rc::clone(&on_remember);
                let focus = focus.clone();

                let prog = progress.clamp(0.0, 1.0);
                let scrim_c = p.scrim.alpha(p.scrim.a * prog);
                let title_text = loc.tr("关闭 Preen", "Close Preen");
                let body_text = if tray_supported {
                    loc.tr(
                        "收起后 Preen 将常驻系统托盘，方便随时一键同步配置或恢复窗口。",
                        "Hide Preen to the system tray for quick sync and instant window access, or quit completely.",
                    )
                } else {
                    loc.tr(
                        "当前桌面未检测到系统托盘，可选择最小化窗口或直接退出 Preen。",
                        "No system tray host detected. You can minimize the window or quit Preen.",
                    )
                };
                let tray_err_text = loc.tr(
                    "无法连接系统托盘服务，可以重试连接，或选择直接退出。",
                    "Unable to reach the system tray service. Retry or choose Quit Preen.",
                );
                let tray_btn_label: SharedString = if connecting {
                    loc.tr("正在连接托盘…", "Connecting tray…").into()
                } else if tray_supported {
                    loc.tr("收起到托盘", "Hide to Tray").into()
                } else {
                    loc.tr("最小化窗口", "Minimize").into()
                };

                let tray_variant = if tray_unavailable {
                    ButtonVariant::Outline
                } else {
                    ButtonVariant::Primary
                };
                let quit_variant = if tray_unavailable {
                    ButtonVariant::Primary
                } else {
                    ButtonVariant::Outline
                };

                apply_stateful_corners(
                    div().id("preen-close-prompt-backdrop").absolute().inset_0(),
                    inner_corners,
                )
                .p(ui_length(20.0))
                .bg(scrim_c)
                .flex()
                .items_center()
                .justify_center()
                .when(is_open, |backdrop| {
                    backdrop.occlude().on_click(move |ev, win, cx| {
                        if !connecting {
                            on_cancel_backdrop(ev, win, cx);
                        }
                    })
                })
                .child(
                    div()
                        .id("preen-close-prompt-card")
                        .when_some(focus, |el, f| el.track_focus(&f))
                        .tab_group()
                        .tab_stop(false)
                        .opacity(prog)
                        .mt(lerp_px(10.0, 0.0, prog))
                        .when(is_open, |card| {
                            card.on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(|_, _, cx| {
                                cx.stop_propagation();
                            })
                        })
                        .w(ui_length(440.0))
                        .max_w_full()
                        .px(ui_length(22.0))
                        .py(ui_length(18.0))
                        .rounded(ui_length(p.radius_lg))
                        .border_1()
                        .border_color(p.border_strong.to_hsla())
                        .bg(p.surface)
                        .shadow_xl()
                        .flex()
                        .flex_col()
                        .gap(ui_length(14.0))
                        .child(
                            div()
                                .text_size(ui_length(15.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text.to_hsla())
                                .child(title_text),
                        )
                        .child(
                            div()
                                .text_size(ui_length(12.5))
                                .text_color(p.muted.to_hsla())
                                .child(body_text),
                        )
                        .child(animated_collapse(
                            "preen-close-prompt-tray-err",
                            tray_unavailable,
                            DURATION_FAST,
                            div()
                                .px(ui_length(10.0))
                                .py(ui_length(8.0))
                                .rounded(ui_length(p.radius_sm))
                                .bg(p.danger.alpha(0.10))
                                .border_1()
                                .border_color(p.danger.alpha(0.32).to_hsla())
                                .text_size(ui_length(12.0))
                                .text_color(p.danger.to_hsla())
                                .child(tray_err_text),
                        ))
                        .child(div().flex().child(remember_close_checkbox(
                            &p,
                            loc,
                            remember_choice,
                            is_open && !connecting,
                            move |ev, win, cx| on_remember(ev, win, cx),
                        )))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap(ui_length(8.0))
                                .pt(ui_length(2.0))
                                .child(button(
                                    "preen-close-cancel",
                                    &p,
                                    loc.tr("取消", "Cancel"),
                                    ButtonVariant::Ghost,
                                    ButtonSize::Small,
                                    None,
                                    false,
                                    !is_open || connecting,
                                    None,
                                    move |ev, win, cx| on_cancel_btn(ev, win, cx),
                                ))
                                .child(button(
                                    "preen-close-quit",
                                    &p,
                                    loc.tr("退出 Preen", "Quit Preen"),
                                    quit_variant,
                                    ButtonSize::Small,
                                    None,
                                    false,
                                    !is_open,
                                    None,
                                    move |ev, win, cx| on_quit(ev, win, cx),
                                ))
                                .child(button_with_spinner(
                                    "preen-close-hide-tray",
                                    &p,
                                    tray_btn_label,
                                    tray_variant,
                                    ButtonSize::Small,
                                    connecting.then_some(IconName::Refresh),
                                    connecting,
                                    false,
                                    !is_open || connecting,
                                    None,
                                    move |ev, win, cx| on_tray(ev, win, cx),
                                )),
                        ),
                )
                .into_any_element()
            },
        )
    }
}

fn remember_close_checkbox(
    p: &ThemePalette,
    loc: UiLocale,
    checked: bool,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let p = *p;
    let label = loc.tr("记住我的选择", "Remember my choice");
    with_focus_visible(move |show_focus| {
        div()
            .id("preen-remember-close-choice")
            .flex()
            .items_center()
            .gap(ui_length(8.0))
            .px(ui_length(4.0))
            .py(ui_length(4.0))
            .rounded(ui_length(p.radius_sm))
            .border_1()
            .border_color(perch_ui::Color::TRANSPARENT.to_hsla())
            .text_size(ui_length(12.0))
            .text_color(p.text.to_hsla())
            .when(enabled, |row| {
                row.tab_index(0)
                    .when(show_focus, |row| {
                        row.focus(move |style| style.border_color(p.accent.to_hsla()))
                    })
                    .cursor_pointer()
                    .hover(move |style| style.bg(p.hover))
                    .on_click(on_click)
            })
            .child(
                div()
                    .w(ui_length(15.0))
                    .h(ui_length(15.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(ui_length(4.0))
                    .border_1()
                    .border_color(if checked {
                        p.accent.to_hsla()
                    } else {
                        p.border_strong.to_hsla()
                    })
                    .when(checked, |box_el| {
                        box_el
                            .bg(p.accent)
                            .child(svg_icon(IconName::Check, 10.5, p.on_accent))
                    }),
            )
            .child(label)
            .into_any_element()
    })
}
