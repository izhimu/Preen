//! Root GPUI Workbench View for Preen: 3-view full-height sidebar + standalone Settings gear
//! (`Ctrl+,` / `⌘,`), `44px` unified topbar with release update indicator, live background host
//! config drift watcher, smooth `PaletteCrossfade` + `.frosted_backdrop()`, `/` search focus,
//! `Esc` layered dismiss, and toast feedback.

mod mcp;
mod modals;
mod overview;
mod skills;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, AppContext, Context, Corners, Entity, FocusHandle, Focusable, FontWeight,
    KeyBinding, KeyDownEvent, MouseButton, Pixels, Subscription, Window, actions, div, prelude::*,
    px,
};
use perch_ui::{
    IconName, TextInput, ThemeDescriptor, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, NavBadgeTone, WindowChromeLabels, WindowChromeTone,
        apply_corners, button, icon_button, inner_window_corner_radii, sidebar_footer_bar,
        sidebar_nav_item, sidebar_nav_track, toast_overlay, unified_topbar, window_controls,
        window_corner_radii, window_resize_handles,
    },
    icons::svg_icon,
    motion::{
        DURATION_FAST, DURATION_STANDARD, PageTransition, PaletteCrossfade, ambient_pulse_window,
        animated_presence_with_cx, is_reduced, schedule_throttled_refresh, track_focus_visibility,
    },
    theme::BASE_REM_SIZE,
    ui_length,
};

use crate::{
    adapters::{adapter_for, compute_host_fingerprint},
    core::{
        apply::{
            delete_managed_mcp, delete_managed_skill, scan_host_agents, set_mcp_agents_enabled,
            set_skill_agents_enabled, update_managed_git_skill, upsert_managed_mcp,
        },
        mcp_probe::probe_mcp_server,
        model::{AgentId, McpServerEntry, McpTransport},
        registry::{OwnershipLedger, PreenConfig},
        skill_store::{
            create_new_skill, import_git_skill, import_local_skill_dir, inspect_skill,
            update_skill_metadata,
        },
    },
    gui::{
        shell::{
            MACOS_TRAFFIC_LIGHT_CLEARANCE_X, SIDEBAR_WIDTH, WINDOW_CORNER_RADIUS,
            compositor_supports_window_blur, handle_csd_titlebar_mouse_down,
            macos_traffic_light_inset_active, platform_window_background,
            uses_custom_window_controls,
        },
        state::{
            ActiveModal, McpListFilter, PrimaryView, RuntimeState, SettingsCategory,
            SkillListFilter, SkillModalMode, UiLocale, UiPreferences, ZOOM_RANGE,
        },
        theme::{PreenTheme, ThemeFilter},
    },
    platform::PreenPaths,
    update::Updater,
};

actions!(
    preen_workbench,
    [
        SwitchOverview,
        SwitchSkills,
        SwitchMcp,
        ToggleSettings,
        ToggleThemeMode,
    ]
);

pub const fn mod_shortcut_prefix() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    }
}

pub fn bind_preen_keys(cx: &mut App, initial_theme: PreenTheme) {
    perch_ui::init(cx, initial_theme);
    cx.bind_keys([
        KeyBinding::new("secondary-1", SwitchOverview, None),
        KeyBinding::new("secondary-2", SwitchSkills, None),
        KeyBinding::new("secondary-3", SwitchMcp, None),
        KeyBinding::new("secondary-,", ToggleSettings, None),
        KeyBinding::new("secondary-d", ToggleThemeMode, None),
    ]);
}

struct ActiveToast {
    message: String,
    shown_at: Instant,
}

pub struct PreenAppView {
    pub(super) paths: PreenPaths,
    pub(super) config: PreenConfig,
    pub(super) ledger: OwnershipLedger,
    pub(super) ui_prefs: UiPreferences,
    pub(super) updater: Updater,
    pub(super) active_view: PrimaryView,
    pub(super) active_modal: Option<ActiveModal>,
    last_modal: Option<ActiveModal>,
    pub(super) runtime: RuntimeState,

    root_focus: FocusHandle,
    pub(super) skill_search_input: Entity<TextInput>,
    pub(super) mcp_search_input: Entity<TextInput>,

    // Skill create/import/edit modal inputs
    pub(super) skill_path_input: Entity<TextInput>,
    pub(super) skill_git_url_input: Entity<TextInput>,
    pub(super) skill_git_subpath_input: Entity<TextInput>,
    pub(super) skill_id_input: Entity<TextInput>,
    pub(super) skill_desc_input: Entity<TextInput>,
    pub(super) skill_tags_input: Entity<TextInput>,

    // MCP create/edit modal inputs
    pub(super) mcp_id_input: Entity<TextInput>,
    pub(super) mcp_command_input: Entity<TextInput>,
    pub(super) mcp_args_input: Entity<TextInput>,
    pub(super) mcp_url_input: Entity<TextInput>,
    pub(super) mcp_secret_kv_input: Entity<TextInput>,

    theme_fade: PaletteCrossfade,
    theme_was_animating: bool,
    last_blur_active: Option<bool>,
    view_transition: PageTransition,
    pulse_origin: Instant,
    toast: Option<ActiveToast>,
    _bounds_sub: Subscription,
}

impl Focusable for PreenAppView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl PreenAppView {
    pub fn new(
        paths: PreenPaths,
        mut config: PreenConfig,
        mut ledger: OwnershipLedger,
        ui_prefs: UiPreferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let scan_report = scan_host_agents(&paths, &mut config, &mut ledger, None)
            .unwrap_or_else(|_| crate::core::apply::HostScanReport {
                agents: Vec::new(),
                imported_skills: Vec::new(),
                imported_mcps: Vec::new(),
                total_unmanaged: 0,
            });
        let host_fingerprint = compute_host_fingerprint(&paths);
        let selected_skill = config.skills.keys().next().cloned();
        let selected_mcp = config.mcp_servers.keys().next().cloned();
        let loc = ui_prefs.locale;

        let skill_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr("搜索技能名称、简介或标签 (/)", "Search skills, summaries, or tags (/)"),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });
        let mcp_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr("搜索 MCP 服务或端点 (/)", "Search MCP servers or endpoints (/)"),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });

        let skill_path_input =
            cx.new(|cx| TextInput::new(cx, "", "~/code/my-skills/rust-gpui-craft"));
        let skill_git_url_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                "https://github.com/anthropics/skills/tree/main/skills/webapp-testing",
            )
        });
        let skill_git_subpath_input =
            cx.new(|cx| TextInput::monospace(cx, "", "skills/webapp-testing"));
        let skill_id_input = cx.new(|cx| TextInput::new(cx, "", "rust-gpui-craft"));
        let skill_desc_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr("简述该技能解决的核心任务与触发场景", "Concise summary of what this skill does"),
            )
        });
        let skill_tags_input = cx.new(|cx| TextInput::new(cx, "", "rust, gpui"));

        let mcp_id_input = cx.new(|cx| TextInput::new(cx, "", "waldo / postgres-local"));
        let mcp_command_input = cx.new(|cx| TextInput::monospace(cx, "", "npx"));
        let mcp_args_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                "-y @modelcontextprotocol/server-postgres postgresql://localhost/dev",
            )
        });
        let mcp_url_input =
            cx.new(|cx| TextInput::monospace(cx, "", "http://127.0.0.1:8787/mcp"));
        let mcp_secret_kv_input = cx.new(|cx| {
            TextInput::monospace(cx, "", "Authorization=Bearer ${env:WALDO_MCP_TOKEN}")
                .with_password(true, true)
        });

        let root_focus = cx.focus_handle();
        window.focus(&root_focus);
        window.set_rem_size(px(BASE_REM_SIZE * ui_prefs.zoom_factor()));

        let bounds_sub = cx.observe_window_bounds(window, |this, win, _cx| {
            if !win.is_maximized() && !win.is_fullscreen() {
                let sz = win.viewport_size();
                let w = f32::from(sz.width).round() as u32;
                let h = f32::from(sz.height).round() as u32;
                if w >= 820
                    && h >= 560
                    && (this.ui_prefs.window_width != w || this.ui_prefs.window_height != h)
                {
                    this.ui_prefs.window_width = w;
                    this.ui_prefs.window_height = h;
                    let _ = this.ui_prefs.save(&this.paths);
                }
            }
        });

        let updater = Updater::default();

        // Silent startup release check (non-blocking)
        let updater_bg = updater.clone();
        cx.spawn(async move |view, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(2))
                .await;
            let _ = cx
                .background_executor()
                .spawn(async move { updater_bg.check_auto() })
                .await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();

        // Lightweight zero-parsing host file drift watcher (every 4s checks mtimes in background)
        let watch_paths = paths.clone();
        cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(4))
                    .await;
                let wp = watch_paths.clone();
                let fp = cx
                    .background_executor()
                    .spawn(async move { compute_host_fingerprint(&wp) })
                    .await;
                let keep_running = view.update(cx, |this, cx| {
                    if !this.runtime.submitting_git_import
                        && this.runtime.pulling_git_skill.is_none()
                        && fp != this.runtime.host_fingerprint
                    {
                        this.runtime.host_fingerprint = fp;
                        if let Ok(fresh_cfg) = PreenConfig::load_or_default(&this.paths) {
                            this.config = fresh_cfg;
                        }
                        if let Ok(fresh_ledger) = OwnershipLedger::load_or_default(&this.paths) {
                            this.ledger = fresh_ledger;
                        }
                        if let Ok(report) =
                            scan_host_agents(&this.paths, &mut this.config, &mut this.ledger, None)
                        {
                            this.runtime.scan_report = report;
                        }
                        cx.notify();
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        })
        .detach();

        let initial_palette = ui_prefs.theme.palette();

        Self {
            paths,
            config,
            ledger,
            ui_prefs,
            updater,
            active_view: PrimaryView::Overview,
            active_modal: None,
            last_modal: None,
            runtime: RuntimeState {
                scan_report,
                host_fingerprint,
                selected_skill,
                selected_mcp,
                skill_filter: SkillListFilter::All,
                mcp_filter: McpListFilter::All,
                reveal_mcp_secrets: false,
                probing_mcp: None,
                probe_reports: BTreeMap::new(),
                pulling_git_skill: None,
                submitting_git_import: false,
                settings_category: SettingsCategory::Appearance,
                theme_filter: ThemeFilter::All,
                skill_modal_mode: SkillModalMode::ImportLocal,
                mcp_modal_transport: McpTransport::Stdio,
                modal_error: None,
            },
            root_focus,
            skill_search_input,
            mcp_search_input,
            skill_path_input,
            skill_git_url_input,
            skill_git_subpath_input,
            skill_id_input,
            skill_desc_input,
            skill_tags_input,
            mcp_id_input,
            mcp_command_input,
            mcp_args_input,
            mcp_url_input,
            mcp_secret_kv_input,
            theme_fade: PaletteCrossfade::new(initial_palette),
            theme_was_animating: false,
            last_blur_active: None,
            view_transition: PageTransition::new(0, DURATION_STANDARD, 8.0),
            pulse_origin: Instant::now(),
            toast: None,
            _bounds_sub: bounds_sub,
        }
    }

    pub(super) fn show_toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.toast = Some(ActiveToast {
            message: msg.into(),
            shown_at: Instant::now(),
        });
        cx.notify();
    }

    fn current_toast(&mut self) -> Option<(String, f32, bool)> {
        let t = self.toast.as_ref()?;
        let elapsed = t.shown_at.elapsed().as_secs_f32();
        if elapsed >= 2.75 {
            self.toast = None;
            return None;
        }
        if elapsed < 0.16 {
            Some((t.message.clone(), (elapsed / 0.16).clamp(0.0, 1.0), true))
        } else if elapsed < 2.45 {
            Some((t.message.clone(), 1.0, false))
        } else {
            let rem = (2.75 - elapsed) / 0.30;
            Some((t.message.clone(), rem.clamp(0.0, 1.0), true))
        }
    }

    pub(super) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_modal = None;
        self.runtime.modal_error = None;
        window.focus(&self.root_focus);
        cx.notify();
    }

    pub(super) fn apply_theme(&mut self, next: PreenTheme, cx: &mut Context<Self>) {
        if self.ui_prefs.theme == next {
            return;
        }
        self.ui_prefs.theme = next;
        let _ = self.ui_prefs.save(&self.paths);
        perch_ui::set_theme(cx, next);
        cx.notify();
    }

    pub(super) fn apply_locale(&mut self, next: UiLocale, cx: &mut Context<Self>) {
        if self.ui_prefs.locale == next {
            return;
        }
        self.ui_prefs.locale = next;
        let _ = self.ui_prefs.save(&self.paths);
        cx.notify();
    }

    pub(super) fn step_zoom(&mut self, delta: i16, cx: &mut Context<Self>) {
        let next = (self.ui_prefs.zoom_percent as i16 + delta)
            .clamp(*ZOOM_RANGE.start() as i16, *ZOOM_RANGE.end() as i16) as u16;
        if next != self.ui_prefs.zoom_percent {
            self.ui_prefs.zoom_percent = next;
            let _ = self.ui_prefs.save(&self.paths);
            cx.notify();
        }
    }

    pub(super) fn open_path_in_system(&mut self, path: &Path, cx: &mut Context<Self>) {
        if let Err(err) = open::that(path) {
            self.show_toast(format!("打开目录失败：{err}"), cx);
        }
    }

    pub(super) fn open_url_in_browser(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(err) = open::that(url) {
            self.show_toast(format!("打开链接失败：{err}"), cx);
        }
    }

    pub(super) fn refresh_host_scan(&mut self, show_notice: bool, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        match scan_host_agents(&self.paths, &mut self.config, &mut self.ledger, None) {
            Ok(report) => {
                let unmanaged = report.total_unmanaged;
                self.runtime.scan_report = report;
                self.runtime.host_fingerprint = compute_host_fingerprint(&self.paths);
                if show_notice {
                    if unmanaged > 0 {
                        let msg = match loc {
                            UiLocale::ZhCn => {
                                format!("扫描完成：发现 {unmanaged} 项外部未纳管配置")
                            }
                            UiLocale::EnUs => {
                                format!("Scan complete: {unmanaged} unmanaged items detected")
                            }
                        };
                        self.show_toast(msg, cx);
                    } else {
                        self.show_toast(
                            loc.tr(
                                "扫描完成：所有客户端配置已同步",
                                "Scan complete: all client configs in sync",
                            ),
                            cx,
                        );
                    }
                } else {
                    cx.notify();
                }
            }
            Err(err) => {
                self.show_toast(format!("{}: {err}", loc.tr("扫描失败", "Scan failed")), cx);
            }
        }
    }

    pub(super) fn import_unmanaged_assets(
        &mut self,
        scope: Option<AgentId>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        match scan_host_agents(&self.paths, &mut self.config, &mut self.ledger, Some(scope)) {
            Ok(report) => {
                let s_cnt = report.imported_skills.len();
                let m_cnt = report.imported_mcps.len();
                if self.runtime.selected_skill.is_none() {
                    self.runtime.selected_skill = self.config.skills.keys().next().cloned();
                }
                if self.runtime.selected_mcp.is_none() {
                    self.runtime.selected_mcp = self.config.mcp_servers.keys().next().cloned();
                }
                self.runtime.scan_report = report;
                self.runtime.host_fingerprint = compute_host_fingerprint(&self.paths);
                let msg = match loc {
                    UiLocale::ZhCn => format!("已导入 {s_cnt} 项 Skills 与 {m_cnt} 项 MCP 服务"),
                    UiLocale::EnUs => format!("Imported {s_cnt} Skills and {m_cnt} MCP servers"),
                };
                self.show_toast(msg, cx);
            }
            Err(err) => self.show_toast(format!("{}: {err}", loc.tr("导入失败", "Import failed")), cx),
        }
    }

    pub(super) fn toggle_skill_on_agent(
        &mut self,
        skill_id: &str,
        agent: AgentId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let targets: BTreeSet<AgentId> = [agent].into_iter().collect();
        match set_skill_agents_enabled(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            skill_id,
            &targets,
            enabled,
        ) {
            Ok(()) => {
                self.refresh_host_scan(false, cx);
                let msg = match (loc, enabled) {
                    (UiLocale::ZhCn, true) => {
                        format!("{} 上已启用技能 `{skill_id}`", agent.display_name())
                    }
                    (UiLocale::ZhCn, false) => {
                        format!("{} 上已停用技能 `{skill_id}`", agent.display_name())
                    }
                    (UiLocale::EnUs, true) => {
                        format!("Enabled `{skill_id}` on {}", agent.display_name())
                    }
                    (UiLocale::EnUs, false) => {
                        format!("Disabled `{skill_id}` on {}", agent.display_name())
                    }
                };
                self.show_toast(msg, cx);
            }
            Err(err) => self.show_toast(format!("Error: {err}"), cx),
        }
    }

    pub(super) fn toggle_mcp_on_agent(
        &mut self,
        server_id: &str,
        agent: AgentId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let targets: BTreeSet<AgentId> = [agent].into_iter().collect();
        match set_mcp_agents_enabled(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            server_id,
            &targets,
            enabled,
        ) {
            Ok(()) => {
                self.refresh_host_scan(false, cx);
                let msg = match (loc, enabled) {
                    (UiLocale::ZhCn, true) => {
                        format!("{} 配置已接入 `{server_id}`", agent.display_name())
                    }
                    (UiLocale::ZhCn, false) => {
                        format!("{} 配置已移除 `{server_id}`", agent.display_name())
                    }
                    (UiLocale::EnUs, true) => {
                        format!("Connected `{server_id}` on {}", agent.display_name())
                    }
                    (UiLocale::EnUs, false) => {
                        format!("Removed `{server_id}` from {}", agent.display_name())
                    }
                };
                self.show_toast(msg, cx);
            }
            Err(err) => self.show_toast(format!("Error: {err}"), cx),
        }
    }

    pub(super) fn restore_agent_latest_backup(&mut self, agent: AgentId, cx: &mut Context<Self>) {
        match adapter_for(agent).restore_backup(&self.paths) {
            Ok(_) => {
                self.refresh_host_scan(false, cx);
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已恢复 {} 的最近备份快照", agent.display_name()),
                    UiLocale::EnUs => format!("Restored latest snapshot for {}", agent.display_name()),
                };
                self.show_toast(msg, cx);
            }
            Err(err) => self.show_toast(format!("Error: {err}"), cx),
        }
    }

    pub(super) fn open_skill_create_modal(&mut self, cx: &mut Context<Self>) {
        self.skill_path_input.update(cx, |i, cx| i.clear(cx));
        self.skill_git_url_input.update(cx, |i, cx| i.clear(cx));
        self.skill_git_subpath_input.update(cx, |i, cx| i.clear(cx));
        self.skill_id_input.update(cx, |i, cx| i.clear(cx));
        self.skill_desc_input.update(cx, |i, cx| i.clear(cx));
        self.skill_tags_input.update(cx, |i, cx| i.clear(cx));
        self.runtime.modal_error = None;
        self.runtime.submitting_git_import = false;
        self.active_modal = Some(ActiveModal::SkillCreateOrImport);
        cx.notify();
    }

    pub(super) fn open_skill_edit_meta(&mut self, skill_id: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.config.skills.get(skill_id).cloned() else {
            return;
        };
        let info = inspect_skill(&self.paths, skill_id, &entry);
        let tags_str = info.tags.join(", ");
        self.skill_desc_input
            .update(cx, |i, cx| i.set_text(&info.summary, cx));
        self.skill_tags_input
            .update(cx, |i, cx| i.set_text(&tags_str, cx));
        self.runtime.modal_error = None;
        self.active_modal = Some(ActiveModal::SkillEditMeta {
            skill_id: skill_id.to_owned(),
        });
        cx.notify();
    }

    pub(super) fn submit_skill_edit_meta(
        &mut self,
        skill_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let desc = self.skill_desc_input.read(cx).text();
        let tags: Vec<String> = self
            .skill_tags_input
            .read(cx)
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(entry) = self.config.skills.get_mut(skill_id) {
            update_skill_metadata(entry, Some(&desc), tags);
            let _ = self.config.save(&self.paths);
            self.runtime.host_fingerprint = compute_host_fingerprint(&self.paths);
        }
        let msg = match self.ui_prefs.locale {
            UiLocale::ZhCn => format!("已更新技能 `{skill_id}` 元信息"),
            UiLocale::EnUs => format!("Updated metadata for `{skill_id}`"),
        };
        self.close_modal(window, cx);
        self.show_toast(msg, cx);
    }

    pub(super) fn trigger_git_skill_pull(&mut self, skill_id: String, cx: &mut Context<Self>) {
        if self.runtime.pulling_git_skill.is_some() {
            return;
        }
        self.runtime.pulling_git_skill = Some(skill_id.clone());
        cx.notify();

        let paths_bg = self.paths.clone();
        let mut config_bg = self.config.clone();
        let ledger_bg = self.ledger.clone();
        let sid_bg = skill_id.clone();

        let task = cx.background_executor().spawn(async move {
            let res = update_managed_git_skill(&paths_bg, &mut config_bg, &ledger_bg, &sid_bg);
            (res, config_bg)
        });

        cx.spawn(async move |view, cx| {
            let (res, updated_cfg) = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.pulling_git_skill = None;
                let loc = this.ui_prefs.locale;
                match res {
                    Ok(Some(sha)) => {
                        this.config = updated_cfg;
                        this.runtime.host_fingerprint = compute_host_fingerprint(&this.paths);
                        let msg = match loc {
                            UiLocale::ZhCn => format!("`{skill_id}` 已更新至最新提交 {sha}"),
                            UiLocale::EnUs => format!("`{skill_id}` updated to commit {sha}"),
                        };
                        this.show_toast(msg, cx);
                    }
                    Ok(None) => {
                        let msg = match loc {
                            UiLocale::ZhCn => format!("`{skill_id}` 当前已是上游最新版本"),
                            UiLocale::EnUs => format!("`{skill_id}` is already up to date"),
                        };
                        this.show_toast(msg, cx);
                    }
                    Err(err) => {
                        this.show_toast(format!("{err:#}"), cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn submit_skill_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let tags: Vec<String> = self
            .skill_tags_input
            .read(cx)
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if self.runtime.skill_modal_mode == SkillModalMode::ImportGit {
            if self.runtime.submitting_git_import {
                return;
            }
            let raw_url = self.skill_git_url_input.read(cx).text();
            if raw_url.trim().is_empty() {
                self.runtime.modal_error = Some(
                    loc.tr(
                        "请输入 Git 仓库地址或 GitHub 子目录 URL",
                        "Please enter a Git URL or GitHub tree URL",
                    )
                    .into(),
                );
                cx.notify();
                return;
            }
            let subpath = self.skill_git_subpath_input.read(cx).text();
            let custom_id = self.skill_id_input.read(cx).text();
            let paths_bg = self.paths.clone();
            self.runtime.submitting_git_import = true;
            self.runtime.modal_error = None;
            cx.notify();

            let task = cx.background_executor().spawn(async move {
                import_git_skill(
                    &paths_bg,
                    &raw_url,
                    (!subpath.trim().is_empty()).then_some(subpath.trim()),
                    None,
                    (!custom_id.trim().is_empty()).then_some(custom_id.trim()),
                    tags,
                )
            });

            cx.spawn(async move |view, cx| {
                let res = task.await;
                let _ = view.update(cx, |this, cx| {
                    this.runtime.submitting_git_import = false;
                    match res {
                        Ok((skill_id, entry)) => {
                            this.config.skills.insert(skill_id.clone(), entry);
                            let _ = this.config.save(&this.paths);
                            this.runtime.selected_skill = Some(skill_id.clone());
                            this.active_view = PrimaryView::Skills;
                            this.active_modal = None;
                            this.runtime.modal_error = None;
                            this.refresh_host_scan(false, cx);
                            let msg = match this.ui_prefs.locale {
                                UiLocale::ZhCn => format!("已从 Git 拉取技能 `{skill_id}`"),
                                UiLocale::EnUs => format!("Imported Git skill `{skill_id}`"),
                            };
                            this.show_toast(msg, cx);
                        }
                        Err(err) => {
                            this.runtime.modal_error = Some(format!("{err:#}"));
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            return;
        }

        let res = match self.runtime.skill_modal_mode {
            SkillModalMode::ImportLocal => {
                let raw_path = self.skill_path_input.read(cx).text();
                if raw_path.trim().is_empty() {
                    self.runtime.modal_error = Some(
                        loc.tr(
                            "请选择或输入包含 SKILL.md 的本地目录路径",
                            "Please select or enter a folder containing SKILL.md",
                        )
                        .into(),
                    );
                    cx.notify();
                    return;
                }
                let expanded = crate::platform::expand_tilde(&raw_path, &self.paths.home_dir);
                let custom_id = self.skill_id_input.read(cx).text();
                import_local_skill_dir(
                    &self.paths,
                    &expanded,
                    (!custom_id.trim().is_empty()).then_some(custom_id.trim()),
                    tags,
                )
            }
            SkillModalMode::CreateNew => {
                let id = self.skill_id_input.read(cx).text();
                let desc = self.skill_desc_input.read(cx).text();
                create_new_skill(&self.paths, id.trim(), desc.trim(), "", tags)
            }
            SkillModalMode::ImportGit => unreachable!(),
        };

        match res {
            Ok((skill_id, entry)) => {
                self.config.skills.insert(skill_id.clone(), entry);
                let _ = self.config.save(&self.paths);
                self.runtime.selected_skill = Some(skill_id.clone());
                self.active_view = PrimaryView::Skills;
                self.refresh_host_scan(false, cx);
                self.close_modal(window, cx);
                let msg = match loc {
                    UiLocale::ZhCn => format!("技能 `{skill_id}` 已入库"),
                    UiLocale::EnUs => format!("Skill `{skill_id}` added"),
                };
                self.show_toast(msg, cx);
            }
            Err(err) => {
                self.runtime.modal_error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub(super) fn trigger_update_check(&mut self, cx: &mut Context<Self>) {
        let updater_bg = self.updater.clone();
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { updater_bg.check() });
        cx.spawn(async move |view, cx| {
            let _ = task.await;
            let _ = view.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    pub(super) fn trigger_update_install(&mut self, cx: &mut Context<Self>) {
        let updater_bg = self.updater.clone();
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { updater_bg.install() });
        cx.spawn(async move |view, cx| {
            let res = task.await;
            let _ = view.update(cx, |this, cx| {
                if let Err(err) = res {
                    this.show_toast(format!("{err:#}"), cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn trigger_update_restart(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.updater.restart() {
            Ok(()) => {
                perch_ui::motion::cancel_throttled_refreshes_for_window(window, cx);
                window.remove_window();
                cx.quit();
            }
            Err(err) => self.show_toast(format!("{err:#}"), cx),
        }
    }

    pub(super) fn open_mcp_editor(
        &mut self,
        editing_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.runtime.modal_error = None;
        if let Some(ref id) = editing_id
            && let Some(entry) = self.config.mcp_servers.get(id).cloned()
        {
            self.runtime.mcp_modal_transport = entry.transport;
            self.mcp_id_input.update(cx, |i, cx| i.set_text(id, cx));
            self.mcp_command_input.update(cx, |i, cx| {
                i.set_text(entry.command.as_deref().unwrap_or(""), cx)
            });
            self.mcp_args_input
                .update(cx, |i, cx| i.set_text(&entry.args.join(" "), cx));
            self.mcp_url_input.update(cx, |i, cx| {
                i.set_text(entry.url.as_deref().unwrap_or(""), cx)
            });
            let kv_map = if entry.transport == McpTransport::Stdio {
                &entry.env
            } else {
                &entry.headers
            };
            let kv_str = kv_map
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("; ");
            self.mcp_secret_kv_input
                .update(cx, |i, cx| i.set_text(&kv_str, cx));
        } else {
            self.runtime.mcp_modal_transport = McpTransport::Stdio;
            self.mcp_id_input.update(cx, |i, cx| i.clear(cx));
            self.mcp_command_input.update(cx, |i, cx| i.clear(cx));
            self.mcp_args_input.update(cx, |i, cx| i.clear(cx));
            self.mcp_url_input.update(cx, |i, cx| i.clear(cx));
            self.mcp_secret_kv_input.update(cx, |i, cx| i.clear(cx));
        }
        self.active_modal = Some(ActiveModal::McpEditor { editing_id });
        cx.notify();
    }

    pub(super) fn submit_mcp_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let server_id = self.mcp_id_input.read(cx).text().trim().to_string();
        let transport = self.runtime.mcp_modal_transport;
        let kv_raw = self.mcp_secret_kv_input.read(cx).text();
        let mut parsed_kv = BTreeMap::new();
        for segment in kv_raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let Some((k, v)) = segment.split_once('=') else {
                self.runtime.modal_error =
                    Some(format!("键值对格式需为 KEY=VALUE：`{segment}`"));
                cx.notify();
                return;
            };
            let key = k.trim();
            if key.is_empty() {
                self.runtime.modal_error = Some("键名不能为空".into());
                cx.notify();
                return;
            }
            parsed_kv.insert(key.to_owned(), v.trim().to_owned());
        }

        let preserved_agents = self
            .config
            .mcp_servers
            .get(&server_id)
            .map(|e| e.agents.clone())
            .unwrap_or_default();

        let entry = match transport {
            McpTransport::Stdio => {
                let cmd = self.mcp_command_input.read(cx).text().trim().to_string();
                let args: Vec<String> = self
                    .mcp_args_input
                    .read(cx)
                    .text()
                    .split_whitespace()
                    .map(ToOwned::to_owned)
                    .collect();
                McpServerEntry {
                    transport,
                    command: (!cmd.is_empty()).then_some(cmd),
                    args,
                    env: parsed_kv,
                    url: None,
                    headers: BTreeMap::new(),
                    agents: preserved_agents,
                    description: None,
                }
            }
            McpTransport::Http | McpTransport::Sse => {
                let url = self.mcp_url_input.read(cx).text().trim().to_string();
                McpServerEntry {
                    transport,
                    command: None,
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    url: (!url.is_empty()).then_some(url),
                    headers: parsed_kv,
                    agents: preserved_agents,
                    description: None,
                }
            }
        };

        match upsert_managed_mcp(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            &server_id,
            entry,
        ) {
            Ok(()) => {
                self.runtime.selected_mcp = Some(server_id.clone());
                self.active_view = PrimaryView::Mcp;
                self.refresh_host_scan(false, cx);
                self.close_modal(window, cx);
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已保存 MCP 服务 `{server_id}`"),
                    UiLocale::EnUs => format!("Saved MCP server `{server_id}`"),
                };
                self.show_toast(msg, cx);
            }
            Err(err) => {
                self.runtime.modal_error = Some(format!("{err:#}"));
                cx.notify();
            }
        }
    }

    pub(super) fn confirm_remove_skill(
        &mut self,
        skill_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match delete_managed_skill(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            skill_id,
            true,
        ) {
            Ok(()) => {
                self.runtime.selected_skill = self.config.skills.keys().next().cloned();
                self.refresh_host_scan(false, cx);
                self.close_modal(window, cx);
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已移除技能 `{skill_id}`"),
                    UiLocale::EnUs => format!("Removed skill `{skill_id}`"),
                };
                self.show_toast(msg, cx);
            }
            Err(err) => {
                self.close_modal(window, cx);
                self.show_toast(format!("Error: {err}"), cx);
            }
        }
    }

    pub(super) fn confirm_remove_mcp(
        &mut self,
        server_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match delete_managed_mcp(&self.paths, &mut self.config, &mut self.ledger, server_id) {
            Ok(()) => {
                self.runtime.selected_mcp = self.config.mcp_servers.keys().next().cloned();
                self.refresh_host_scan(false, cx);
                self.close_modal(window, cx);
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已移除 MCP 服务 `{server_id}`"),
                    UiLocale::EnUs => format!("Removed MCP server `{server_id}`"),
                };
                self.show_toast(msg, cx);
            }
            Err(err) => {
                self.close_modal(window, cx);
                self.show_toast(format!("Error: {err}"), cx);
            }
        }
    }

    pub(super) fn trigger_mcp_probe(&mut self, server_id: String, cx: &mut Context<Self>) {
        if self.runtime.probing_mcp.is_some() {
            return;
        }
        let Some(entry) = self.config.mcp_servers.get(&server_id).cloned() else {
            return;
        };
        self.runtime.probing_mcp = Some(server_id.clone());
        cx.notify();

        let sid_bg = server_id.clone();
        let task = cx.background_executor().spawn(async move {
            probe_mcp_server(&sid_bg, &entry, Duration::from_secs(8))
        });

        cx.spawn(async move |view, cx| {
            let report = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.probing_mcp = None;
                let summary_msg = if report.ok {
                    match this.ui_prefs.locale {
                        UiLocale::ZhCn => format!(
                            "`{}` 握手正常：{} ms · {} 个工具（~{} Tokens）",
                            report.server_id,
                            report.latency_ms,
                            report.tools.len(),
                            report.estimated_tokens
                        ),
                        UiLocale::EnUs => format!(
                            "`{}` healthy: {} ms · {} tools (~{} tokens)",
                            report.server_id,
                            report.latency_ms,
                            report.tools.len(),
                            report.estimated_tokens
                        ),
                    }
                } else {
                    format!(
                        "`{}`: {}",
                        report.server_id,
                        report.error.as_deref().unwrap_or("Handshake timeout")
                    )
                };
                this.runtime.probe_reports.insert(server_id, report);
                this.show_toast(summary_msg, cx);
            });
        })
        .detach();
    }

    fn render_sidebar(
        &self,
        p: &ThemePalette,
        inner_corners: Corners<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let macos_inset =
            macos_traffic_light_inset_active(cfg!(target_os = "macos"), window.is_fullscreen());
        let top_pad = if macos_inset { 40.0 } else { 14.0 };
        let skill_cnt = self.config.skills.len();
        let mcp_cnt = self.config.mcp_servers.len();
        let detected_cnt = self
            .runtime
            .scan_report
            .agents
            .iter()
            .filter(|a| a.detected)
            .count();

        let nav_items: Vec<AnyElement> = [
            (PrimaryView::Overview, IconName::Home, None),
            (
                PrimaryView::Skills,
                IconName::FileText,
                (skill_cnt > 0).then(|| (skill_cnt.to_string(), NavBadgeTone::Accent)),
            ),
            (
                PrimaryView::Mcp,
                IconName::Cpu,
                (mcp_cnt > 0).then(|| (mcp_cnt.to_string(), NavBadgeTone::Accent)),
            ),
        ]
        .into_iter()
        .map(|(v, icon, badge)| {
            sidebar_nav_item(
                p,
                ("preen-primary-nav", v.index()),
                v.title_localized(loc),
                icon,
                self.active_view == v,
                badge,
                cx.listener(move |this, _, _, cx| {
                    this.active_view = v;
                    cx.notify();
                }),
            )
        })
        .collect();

        let status_dot_color = if detected_cnt > 0 {
            p.success_bright
        } else {
            p.subtle_text
        };

        let footer_status = match loc {
            UiLocale::ZhCn => format!("{detected_cnt} 个客户端就绪"),
            UiLocale::EnUs => format!("{detected_cnt} clients ready"),
        };

        div()
            .w(ui_length(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .rounded_tl(inner_corners.top_left)
            .rounded_bl(inner_corners.bottom_left)
            .bg(p.panel)
            .border_r_1()
            .border_color(p.border_subtle.to_hsla())
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .pt(ui_length(top_pad))
                            .pb(ui_length(14.0))
                            .px(ui_length(16.0))
                            .when(macos_inset, |d| {
                                d.pl(ui_length(MACOS_TRAFFIC_LIGHT_CLEARANCE_X.min(16.0)))
                            })
                            .on_mouse_down(MouseButton::Left, |ev, win, _| {
                                handle_csd_titlebar_mouse_down(ev, win);
                            })
                            .flex()
                            .items_center()
                            .gap(ui_length(10.0))
                            .child(
                                div()
                                    .w(ui_length(30.0))
                                    .h(ui_length(30.0))
                                    .rounded(ui_length(9.0))
                                    .bg(p.accent.alpha(0.16))
                                    .border_1()
                                    .border_color(p.accent.alpha(0.30).to_hsla())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(svg_icon(IconName::Layers, 16.0, p.accent)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(ui_length(14.5))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.text.to_hsla())
                                            .child("Preen"),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(10.8))
                                            .text_color(p.subtle_text.to_hsla())
                                            .child("Skills & MCP"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .px(ui_length(10.0))
                            .pt(ui_length(4.0))
                            .child(sidebar_nav_track(
                                p,
                                "preen-primary-nav-track",
                                self.active_view.index(),
                                nav_items,
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .p(ui_length(10.0))
                    .border_t_1()
                    .border_color(p.border_subtle.to_hsla())
                    .child(sidebar_footer_bar(
                        p,
                        "preen-sidebar-agent-status",
                        status_dot_color,
                        footer_status,
                        Some(loc.tr("点击重新扫描本机客户端", "Click to rescan local clients")),
                        Some(std::rc::Rc::new(cx.listener(|this, _, _, cx| {
                            this.refresh_host_scan(true, cx);
                        }))),
                        "preen-sidebar-settings-gear",
                        loc.tr("软件设置 (Ctrl+,)", "Settings (Ctrl+,)"),
                        cx.listener(|this, _, _, cx| {
                            this.active_modal = Some(ActiveModal::Settings);
                            cx.notify();
                        }),
                    )),
            )
    }

    fn render_topbar(
        &self,
        p: &ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let mut actions: Vec<AnyElement> = Vec::new();

        let update_snap = self.updater.snapshot();
        if let Some(ref target_ver) = update_snap.target_version {
            let pill_label = match loc {
                UiLocale::ZhCn => format!("新版本 v{target_ver}"),
                UiLocale::EnUs => format!("Update v{target_ver}"),
            };
            actions.push(
                button(
                    "topbar-update-available-pill",
                    p,
                    pill_label,
                    ButtonVariant::Outline,
                    ButtonSize::Small,
                    Some(IconName::Download),
                    false,
                    false,
                    None,
                    cx.listener(|this, _, _, cx| {
                        this.runtime.settings_category = SettingsCategory::Updates;
                        this.active_modal = Some(ActiveModal::Settings);
                        cx.notify();
                    }),
                )
                .into_any_element(),
            );
        }

        match self.active_view {
            PrimaryView::Overview => {}
            PrimaryView::Skills => {
                actions.push(
                    button(
                        "topbar-add-skill-btn",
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
                    )
                    .into_any_element(),
                );
            }
            PrimaryView::Mcp => {
                actions.push(
                    button(
                        "topbar-add-mcp-btn",
                        p,
                        loc.tr("新增 MCP", "Add MCP"),
                        ButtonVariant::Primary,
                        ButtonSize::Small,
                        Some(IconName::Plus),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.open_mcp_editor(None, cx);
                        }),
                    )
                    .into_any_element(),
                );
            }
        }

        let is_dark = self.ui_prefs.theme.is_dark();
        actions.push(
            icon_button(
                "topbar-toggle-theme",
                p,
                if is_dark { IconName::Sun } else { IconName::Moon },
                Some(loc.tr("切换深浅色主题 (Ctrl+D)", "Toggle Dark / Light (Ctrl+D)").into()),
                false,
                cx.listener(|this, _, _, cx| {
                    let next = this.ui_prefs.theme.toggled_mode_pair();
                    this.apply_theme(next, cx);
                }),
            )
            .into_any_element(),
        );

        let csd_controls = uses_custom_window_controls(window).then(|| {
            window_controls(
                p,
                WindowChromeTone::Standard,
                WindowChromeLabels {
                    minimize: loc.tr("最小化", "Minimize"),
                    maximize: loc.tr("最大化", "Maximize"),
                    restore: loc.tr("向下还原", "Restore"),
                    close: loc.tr("关闭", "Close"),
                },
                window.is_window_active(),
                window.is_maximized(),
                |_, win, cx| {
                    perch_ui::motion::cancel_throttled_refreshes_for_window(win, cx);
                    win.remove_window();
                    cx.quit();
                },
            )
        });

        unified_topbar(p, self.active_view.title_localized(loc), actions, csd_controls)
    }
}

impl Render for PreenAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_rem_size(px(BASE_REM_SIZE * self.ui_prefs.zoom_factor()));

        let target_theme = self.ui_prefs.theme;
        if perch_ui::theme::active_theme_id(cx).as_ref() != target_theme.id() {
            perch_ui::set_theme(cx, target_theme);
        }

        let blur_active = self.ui_prefs.window_blur && compositor_supports_window_blur();
        if self.last_blur_active != Some(blur_active) {
            self.last_blur_active = Some(blur_active);
            window.set_background_appearance(platform_window_background(
                cfg!(target_os = "linux"),
                blur_active,
            ));
        }
        let (raw_palette, theme_animating) = self
            .theme_fade
            .step(target_theme.palette(), !is_reduced(cx));
        let p = if blur_active {
            raw_palette.frosted_backdrop()
        } else {
            raw_palette
        };

        if theme_animating || blur_active {
            self.theme_was_animating = true;
            perch_ui::theme::set_blended_palette(cx, Some(p));
            if theme_animating {
                window.request_animation_frame();
            }
        } else if self.theme_was_animating {
            self.theme_was_animating = false;
            perch_ui::theme::set_blended_palette(cx, None);
        }

        let (view_alpha, view_offset_y, view_animating) = self
            .view_transition
            .step(self.active_view.index(), !is_reduced(cx));
        if view_animating {
            window.request_animation_frame();
        }

        let pulse = ambient_pulse_window(window, cx, self.pulse_origin, true);
        let glow_time = pulse.map(|_| self.pulse_origin.elapsed().as_secs_f32());

        let toast_state = self.current_toast();
        if toast_state.as_ref().is_some_and(|(_, _, anim)| *anim) {
            window.request_animation_frame();
        } else if toast_state.is_some() {
            schedule_throttled_refresh(window, cx, Duration::from_millis(80));
        }

        if let Some(ref current_m) = self.active_modal {
            self.last_modal = Some(current_m.clone());
        }
        let modal_open = self.active_modal.is_some();
        let shown_modal = self
            .active_modal
            .clone()
            .or_else(|| self.last_modal.clone());

        let maximized = window.is_maximized() || window.is_fullscreen();
        let client_decorated = matches!(
            window.window_decorations(),
            gpui::Decorations::Client { .. }
        );
        let outer_corners = window_corner_radii(window, WINDOW_CORNER_RADIUS);
        let inner_corners = inner_window_corner_radii(window, WINDOW_CORNER_RADIUS);
        let shell_bg = if blur_active {
            perch_ui::Color::TRANSPARENT
        } else {
            p.background
        };

        let main_canvas = match self.active_view {
            PrimaryView::Overview => self
                .render_overview_view(&p, glow_time, pulse, cx)
                .into_any_element(),
            PrimaryView::Skills => self.render_skills_view(&p, cx).into_any_element(),
            PrimaryView::Mcp => self.render_mcp_view(&p, cx).into_any_element(),
        };

        let modal_layer = shown_modal.map(|modal_kind| {
            let p_modal = p;
            let entity = cx.entity().clone();
            animated_presence_with_cx(
                "preen-modal-presence",
                modal_open,
                DURATION_STANDARD,
                DURATION_FAST,
                move |prog, is_interactive, _win, app| {
                    entity.update(app, |view, cx| {
                        view.render_active_modal(
                            &p_modal,
                            &modal_kind,
                            prog,
                            is_interactive,
                            inner_corners,
                            cx,
                        )
                    })
                },
            )
            .into_any_element()
        });

        let framed = apply_corners(
            div()
                .size_full()
                .bg(shell_bg)
                .overflow_hidden()
                .relative()
                .flex(),
            outer_corners,
        )
        .when(client_decorated && !maximized, |d| {
            d.border_1().border_color(p.border.to_hsla())
        })
        .child(self.render_sidebar(&p, inner_corners, window, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .h_full()
                .rounded_tr(inner_corners.top_right)
                .rounded_br(inner_corners.bottom_right)
                .bg(p.background)
                .flex()
                .flex_col()
                .child(self.render_topbar(&p, window, cx))
                .child(
                    div()
                        .id("preen-main-viewport")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .relative()
                        .top(ui_length(view_offset_y))
                        .opacity(view_alpha)
                        .child(main_canvas),
                ),
        )
        .when_some(modal_layer, |el, overlay| el.child(overlay))
        .when_some(toast_state, |el, (msg, alpha, _)| {
            el.child(toast_overlay(&p, &msg, alpha))
        });

        track_focus_visibility(
            div()
                .size_full()
                .relative()
                .track_focus(&self.root_focus)
                .on_action(cx.listener(|this, _: &SwitchOverview, _, cx| {
                    this.active_view = PrimaryView::Overview;
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SwitchSkills, _, cx| {
                    this.active_view = PrimaryView::Skills;
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SwitchMcp, _, cx| {
                    this.active_view = PrimaryView::Mcp;
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &ToggleSettings, window, cx| {
                    if this.active_modal == Some(ActiveModal::Settings) {
                        this.close_modal(window, cx);
                    } else {
                        this.active_modal = Some(ActiveModal::Settings);
                        cx.notify();
                    }
                }))
                .on_action(cx.listener(|this, _: &ToggleThemeMode, _, cx| {
                    let next = this.ui_prefs.theme.toggled_mode_pair();
                    this.apply_theme(next, cx);
                }))
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    let key = ev.keystroke.key.as_str();
                    let mods = ev.keystroke.modifiers;
                    if key == "escape" {
                        if this.active_modal.is_some() {
                            if !this.runtime.submitting_git_import {
                                this.close_modal(window, cx);
                            }
                            cx.stop_propagation();
                            return;
                        }
                        if this.active_view == PrimaryView::Skills
                            && !this.skill_search_input.read(cx).text().is_empty()
                        {
                            this.skill_search_input.update(cx, |i, cx| i.clear(cx));
                            window.focus(&this.root_focus);
                            cx.notify();
                            return;
                        }
                        if this.active_view == PrimaryView::Mcp
                            && !this.mcp_search_input.read(cx).text().is_empty()
                        {
                            this.mcp_search_input.update(cx, |i, cx| i.clear(cx));
                            window.focus(&this.root_focus);
                            cx.notify();
                            return;
                        }
                    }
                    if key == "/"
                        && !mods.control
                        && !mods.platform
                        && !mods.alt
                        && this.active_modal.is_none()
                    {
                        let skill_focused = this
                            .skill_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let mcp_focused = this
                            .mcp_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        if !skill_focused && !mcp_focused {
                            match this.active_view {
                                PrimaryView::Skills => {
                                    this.skill_search_input.read(cx).focus(window);
                                    cx.stop_propagation();
                                }
                                PrimaryView::Mcp => {
                                    this.mcp_search_input.read(cx).focus(window);
                                    cx.stop_propagation();
                                }
                                PrimaryView::Overview => {}
                            }
                        }
                    }
                }))
                .child(framed)
                .children(window_resize_handles(window)),
        )
    }
}
