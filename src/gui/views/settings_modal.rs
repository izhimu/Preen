//! Responsive Master-Detail Settings Workbench Modal (`settings_workbench_modal`)
//! organized into 4 ergonomic categories:
//! 1. `Appearance`: Amethyst & IDE theme matrix, bilingual ZH/EN, Zoom, Blur, Motion,
//!    Window & System Tray preferences (`CloseAction`, `start_minimized_to_tray`, live tray badge),
//!    and localized keyboard shortcuts.
//! 2. `SkillSourcesAndMount`: Universal & custom skill directories, mount policy, rolling backups.
//! 3. `AgentPaths`: Detected-first 16-client paths, drift/parse health, and 1-click backup restore.
//! 4. `Updates`: GitHub Releases version check and SHA-256 atomic self-update.

use gpui::{
    AnyElement, ClipboardItem, Context, Corners, FontWeight, Pixels, SharedString, div, prelude::*,
    px,
};
use perch_ui::{
    IconName, ThemeDescriptor, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, SettingsWorkbenchFooter, ToggleBadgeTone, button,
        button_with_spinner, key_hint, radio_option_card, segmented_pill_group,
        segmented_pill_item_sized, settings_kv_row, settings_nav_item, settings_page_header,
        settings_section_card, status_dot, theme_swatch_card, toggle_option_card,
    },
    motion::{
        DURATION_FAST, animated_collapse, animated_enter, ease_out_cubic, env_reduce_motion,
        is_reduced, lerp_px, set_reduced,
    },
    ui_length,
};

use crate::{
    adapters::adapter_for,
    core::{
        model::{AgentId, MountPolicy},
        skill_store::BUILTIN_PREEN_SKILL_ID,
    },
    gui::{
        shell::{compositor_supports_window_blur, refresh_compositor_window_blur_support},
        state::{CloseAction, SettingsCategory, ToastTone, UiLocale, ZOOM_RANGE},
        theme::{PreenTheme, ThemeFilter},
        views::{PreenAppView, mod_shortcut_prefix},
    },
    update::{RELEASES_PAGE, UpdatePhase, format_bytes},
};

impl PreenAppView {
    pub(super) fn render_settings_workbench(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let cat = self.runtime.settings_category;
        let reduced = is_reduced(cx);
        let detected_cnt = self
            .runtime
            .scan_report
            .agents
            .iter()
            .filter(|a| a.detected)
            .count();
        let total_assets = self.config.skills.len() + self.config.mcp_servers.len();
        let update_snap = self.updater.snapshot();
        let has_update_dot = matches!(
            update_snap.phase,
            UpdatePhase::Available
                | UpdatePhase::Downloading
                | UpdatePhase::Verifying
                | UpdatePhase::Installing
                | UpdatePhase::ReadyToRestart
        ) || update_snap.target_version.is_some();

        let nav_specs = [
            (
                SettingsCategory::Appearance,
                IconName::Layers,
                SettingsCategory::Appearance.title_localized(loc),
                None,
            ),
            (
                SettingsCategory::SkillSourcesAndMount,
                IconName::Folders,
                SettingsCategory::SkillSourcesAndMount.title_localized(loc),
                None,
            ),
            (
                SettingsCategory::AgentPaths,
                IconName::Activity,
                SettingsCategory::AgentPaths.title_localized(loc),
                (self.runtime.scan_report.total_parse_errors > 0).then_some(p.warning),
            ),
            (
                SettingsCategory::Updates,
                IconName::Download,
                SettingsCategory::Updates.title_localized(loc),
                has_update_dot.then_some(p.accent),
            ),
        ];

        let nav_items: Vec<AnyElement> = nav_specs
            .into_iter()
            .map(|(item_cat, icon, label, dot)| {
                settings_nav_item(
                    p,
                    ("preen-settings-cat", item_cat.index()),
                    icon,
                    label,
                    cat == item_cat,
                    dot,
                    cx.listener(move |this, _, _, cx| {
                        if interactive {
                            this.runtime.settings_category = item_cat;
                            this.runtime.modal_error = None;
                            cx.notify();
                        }
                    }),
                )
            })
            .collect();

        let footer = SettingsWorkbenchFooter {
            status_color: if detected_cnt > 0 {
                p.success_bright
            } else {
                p.muted
            },
            status_pulse: (!reduced && detected_cnt > 0).then_some(0.65),
            status_text: match loc {
                UiLocale::ZhCn => {
                    format!("{detected_cnt}/{} 客户端就绪", AgentId::ALL.len()).into()
                }
                UiLocale::EnUs => {
                    format!("{detected_cnt}/{} clients ready", AgentId::ALL.len()).into()
                }
            },
            summary_text: match loc {
                UiLocale::ZhCn => format!("{total_assets} 项资产").into(),
                UiLocale::EnUs => format!("{total_assets} assets").into(),
            },
            version_text: format!("Preen v{}", env!("CARGO_PKG_VERSION")).into(),
        };

        let raw_pane = match cat {
            SettingsCategory::Appearance => self.render_settings_appearance_pane(layout, p, cx),
            SettingsCategory::SkillSourcesAndMount => self.render_settings_mount_pane(p, cx),
            SettingsCategory::AgentPaths => self.render_settings_agent_paths_pane(p, cx),
            SettingsCategory::Updates => self.render_settings_updates_pane(p, cx),
        };
        let slot = std::rc::Rc::new(std::cell::RefCell::new(Some(raw_pane)));
        let animated_pane = animated_enter(
            ("preen-settings-pane-enter", cat.index()),
            DURATION_FAST,
            ease_out_cubic,
            move |delta| {
                let inner = slot.borrow_mut().take().unwrap_or_else(div);
                div()
                    .w_full()
                    .opacity(delta)
                    .mt(lerp_px(4.0, 0.0, delta))
                    .child(inner)
                    .into_any_element()
            },
        );

        let (width, height) = layout.settings_size();
        super::workbench::settings_workbench_modal_sized(
            p,
            "preen-settings-workbench",
            loc.tr("软件设置", "Settings"),
            loc.tr(
                "管理紫晶工作台外观、系统托盘行为、技能目录源、挂载备份与版本更新",
                "Manage Amethyst workbench theme, system tray, skill directories, mount backups, and updates",
            ),
            loc.tr("偏好设置", "PREFERENCES"),
            cat.index(),
            nav_items,
            footer,
            animated_pane,
            None,
            progress,
            interactive,
            scrim_corners,width,height,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_settings_appearance_pane(
        &self,
        layout: crate::gui::shell::Viewport,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let active_theme = self.ui_prefs.theme;
        let filter = self.runtime.theme_filter;
        let zoom = self.ui_prefs.zoom_percent;
        let blur_supported = compositor_supports_window_blur();
        let forced_motion = env_reduce_motion();
        let mod_prefix = mod_shortcut_prefix();
        let tray_available = self.tray_controller.is_available();
        let close_action = self.ui_prefs.close_action;

        let filter_pills: Vec<AnyElement> = ThemeFilter::ALL
            .into_iter()
            .map(|f| {
                segmented_pill_item_sized(
                    p,
                    ("preen-theme-filter", f.index()),
                    f.label_localized(loc),
                    None,
                    filter == f,
                    None,
                    false,
                    10.0,
                    4.0,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.runtime.theme_filter = f;
                        cx.notify();
                    }),
                )
            })
            .collect();

        let locale_pills: Vec<AnyElement> = UiLocale::ALL
            .into_iter()
            .map(|lang| {
                segmented_pill_item_sized(
                    p,
                    ("preen-locale-pill", lang.index()),
                    lang.label(),
                    None,
                    loc == lang,
                    None,
                    false,
                    11.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.apply_locale(lang, cx);
                    }),
                )
            })
            .collect();

        let close_action_pills: Vec<AnyElement> = CloseAction::ALL
            .into_iter()
            .map(|act| {
                segmented_pill_item_sized(
                    p,
                    ("preen-close-action-pill", act.index()),
                    act.label_localized(loc),
                    None,
                    close_action == act,
                    None,
                    false,
                    10.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        if this.ui_prefs.close_action != act {
                            this.ui_prefs.close_action = act;
                            let _ = this.ui_prefs.save(&this.paths);
                            cx.notify();
                        }
                    }),
                )
            })
            .collect();

        let filtered: Vec<PreenTheme> = PreenTheme::ALL
            .into_iter()
            .filter(|cand| filter.matches(*cand))
            .collect();

        let mut theme_grid = div().w_full().flex().flex_col().gap(ui_length(10.0));
        let cols = layout.theme_columns();
        for pair in filtered.chunks(cols) {
            let mut row = div().w_full().flex().gap(ui_length(10.0));
            for &cand in pair {
                let swatch_p = cand.palette();
                let default_badge =
                    (cand == PreenTheme::PreenDark).then(|| loc.tr("默认", "Default").into());
                row = row.child(theme_swatch_card(
                    p,
                    ("preen-theme-swatch", cand as usize),
                    &swatch_p,
                    cand.name_localized(loc),
                    cand.subtitle_localized(loc),
                    default_badge,
                    cand == active_theme,
                    cx.listener(move |this, _, _, cx| {
                        this.apply_theme(cand, cx);
                    }),
                ));
            }
            for _ in 0..crate::gui::shell::empty_slots(cols, pair.len()) {
                row = row.child(div().flex_1().min_w_0());
            }
            theme_grid = theme_grid.child(row);
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            .child(settings_page_header(
                p,
                loc.tr("外观与交互", "Appearance & Interaction"),
                loc.tr(
                    "管理界面主题、显示语言、全局缩放、系统托盘与关闭行为、背景模糊及键盘快捷键。",
                    "Manage workbench theme, language, UI zoom, system tray & close behavior, backdrop blur, and shortcuts.",
                ),
                None,
            ))
            .child(
                settings_section_card(p, loc.tr("界面主题", "Workbench Theme"))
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
                                    .min_w_0()
                                    .text_size(ui_length(12.0))
                                    .text_color(p.muted.to_hsla())
                                    .child(loc.tr(
                                        "提供 10 套工作台主题，默认紫晶深/浅色（Amethyst），切换即刻生效。",
                                        "10 validated palettes led by Preen Amethyst Dark & Light. Changes apply immediately.",
                                    )),
                            )
                            .child(segmented_pill_group(
                                p,
                                "preen-theme-filter-bar",
                                filter.index(),
                                false,
                                filter_pills,
                            )),
                    )
                    .child(theme_grid)
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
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
                                    .text_size(ui_length(12.0))
                                    .text_color(p.muted.to_hsla())
                                    .child(match loc {
                                        UiLocale::ZhCn => format!(
                                            "当前主题：{}（{}）",
                                            active_theme.name_localized(loc),
                                            active_theme.subtitle_localized(loc)
                                        ),
                                        UiLocale::EnUs => format!(
                                            "Current: {} ({})",
                                            active_theme.name_localized(loc),
                                            active_theme.subtitle_localized(loc)
                                        ),
                                    }),
                            )
                            .child(button(
                                "preen-reset-theme-btn",
                                p,
                                loc.tr("恢复默认主题", "Reset Default"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                None,
                                false,
                                active_theme == PreenTheme::PreenDark,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.apply_theme(PreenTheme::PreenDark, cx);
                                }),
                            )),
                    ),
            )
            .child(
                settings_section_card(p, loc.tr("语言、缩放与动效", "Language, Zoom & Motion"))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(3.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text.to_hsla())
                                            .child(loc.tr("界面语言", "Interface Language")),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .child(loc.tr(
                                                "实时切换工作台、托盘菜单、弹窗与搜索占位文案。",
                                                "Switch workbench, tray menu, dialogs, and search placeholders live.",
                                            )),
                                    ),
                            )
                            .child(segmented_pill_group(
                                p,
                                "preen-locale-group",
                                loc.index(),
                                false,
                                locale_pills,
                            )),
                    )
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(ui_length(12.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(3.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text.to_hsla())
                                            .child(loc.tr("全局界面缩放", "Global UI Zoom")),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .child(loc.tr(
                                                "基于 16px 动态基准调整字号与控件密度（85% – 125%）。",
                                                "Scale typography and spacing smoothly from a 16px base (85% – 125%).",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .child(button(
                                        "preen-zoom-dec",
                                        p,
                                        "−",
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        None,
                                        false,
                                        zoom <= *ZOOM_RANGE.start(),
                                        None,
                                        cx.listener(|this, _, _, cx| {
                                            this.step_zoom(-5, cx);
                                        }),
                                    ))
                                    .child(
                                        div()
                                            .w(ui_length(52.0))
                                            .font_family("monospace")
                                            .text_size(ui_length(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text.to_hsla())
                                            .flex()
                                            .justify_center()
                                            .child(format!("{zoom}%")),
                                    )
                                    .child(button(
                                        "preen-zoom-inc",
                                        p,
                                        "+",
                                        ButtonVariant::Outline,
                                        ButtonSize::Small,
                                        None,
                                        false,
                                        zoom >= *ZOOM_RANGE.end(),
                                        None,
                                        cx.listener(|this, _, _, cx| {
                                            this.step_zoom(5, cx);
                                        }),
                                    )),
                            ),
                    )
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(toggle_option_card(
                        p,
                        "preen-toggle-window-blur",
                        self.ui_prefs.window_blur && blur_supported,
                        loc.tr("窗口背景高斯模糊", "Compositor Backdrop Blur"),
                        Some(if blur_supported {
                            (
                                loc.tr("毛玻璃合成", "Frosted Active").into(),
                                ToggleBadgeTone::Success,
                            )
                        } else {
                            (
                                loc.tr("已安全回退实色", "Opaque Fallback").into(),
                                ToggleBadgeTone::Amber,
                            )
                        }),
                        if blur_supported {
                            loc.tr(
                                "启用系统合成器级背景毛玻璃与半透明明度层次。",
                                "Enable OS compositor frosted backdrop and translucent surface ladder.",
                            )
                        } else {
                            loc.tr(
                                "当前桌面合成器未广播背景模糊能力，已自动回退为不透明实色以保障文字清晰度。",
                                "Current compositor does not advertise blur; safely fallen back to opaque surfaces.",
                            )
                        },
                        None,
                        cx.listener(move |this, _, _, cx| {
                            let supported = refresh_compositor_window_blur_support();
                            if supported {
                                this.ui_prefs.window_blur = !this.ui_prefs.window_blur;
                                let _ = this.ui_prefs.save(&this.paths);
                            } else {
                                let msg = this.ui_prefs.locale.tr(
                                    "当前桌面合成器未启用背景模糊，已保持实色回退",
                                    "Backdrop blur unavailable on current compositor; keeping opaque fallback",
                                );
                                this.show_toast_toned(msg, ToastTone::Warning, cx);
                            }
                            cx.notify();
                        }),
                    ))
                    .child(toggle_option_card(
                        p,
                        "preen-toggle-reduce-motion",
                        forced_motion || self.ui_prefs.reduce_motion,
                        loc.tr("减弱界面动画", "Reduce Motion"),
                        forced_motion.then_some((
                            loc.tr("环境变量覆盖", "Env Override").into(),
                            ToggleBadgeTone::Amber,
                        )),
                        loc.tr(
                            "关闭环境呼吸脉冲与滑动过渡，界面状态切换瞬时完成。",
                            "Disable ambient breathing pulses and slide transitions for instant state switches.",
                        ),
                        None,
                        cx.listener(move |this, _, _, cx| {
                            if forced_motion {
                                return;
                            }
                            this.ui_prefs.reduce_motion = !this.ui_prefs.reduce_motion;
                            set_reduced(cx, this.ui_prefs.reduce_motion);
                            let _ = this.ui_prefs.save(&this.paths);
                            cx.notify();
                        }),
                    )),
            )
            // Window & System Tray Card (harmonized with #6 / window_tray.rs)
            .child(
                settings_section_card(p, loc.tr("窗口与系统托盘", "Window & System Tray"))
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
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(3.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text.to_hsla())
                                            .child(loc.tr("关闭主窗口时", "When Closing Main Window")),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .child(loc.tr(
                                                "控制点击右上角关闭按钮时的默认行为；托盘驻留期间仍支持一键同步与漂移监听。",
                                                "Choose what happens on window close; resident tray supports quick sync and drift monitoring.",
                                            )),
                                    ),
                            )
                            .child(segmented_pill_group(
                                p,
                                "preen-close-action-group",
                                close_action.index(),
                                false,
                                close_action_pills,
                            )),
                    )
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(toggle_option_card(
                        p,
                        "preen-toggle-start-minimized",
                        self.ui_prefs.start_minimized_to_tray,
                        loc.tr("启动时静默驻留系统托盘", "Start Minimized to System Tray"),
                        Some(if tray_available {
                            (
                                loc.tr("托盘在线", "Tray Online").into(),
                                ToggleBadgeTone::Success,
                            )
                        } else {
                            (
                                loc.tr("未检测到托盘", "Tray Unavailable").into(),
                                ToggleBadgeTone::Amber,
                            )
                        }),
                        loc.tr(
                            "下次启动 Preen 时不弹出主窗口，直接驻留系统托盘待命（若当前桌面无托盘服务将自动正常打开窗口）。",
                            "Launch directly into the system tray without opening the main window (opens normally if no tray host is present).",
                        ),
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.ui_prefs.start_minimized_to_tray =
                                !this.ui_prefs.start_minimized_to_tray;
                            let _ = this.ui_prefs.save(&this.paths);
                            cx.notify();
                        }),
                    )),
            )
            .child(
                settings_section_card(p, loc.tr("键盘导航参考", "Keyboard Shortcuts")).child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_x(ui_length(22.0))
                        .gap_y(ui_length(10.0))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}K"),
                            loc.tr("快捷命令面板", "Quick Command Palette"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix},"),
                            loc.tr("打开或关闭软件设置", "Toggle Settings"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}1..6"),
                            loc.tr(
                                "切换总览 / Skills / MCP / Agents / 供应商 / 工作流",
                                "Switch Overview / Skills / MCP / Agents / Providers / Workflows",
                            ),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}Shift+S"),
                            loc.tr("自动配置与同步预览", "Auto-Configure Preview"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}R"),
                            loc.tr("重新扫描客户端", "Rescan Clients"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}N"),
                            loc.tr("新建或导入当前页资产", "Add Asset in Active View"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}D"),
                            loc.tr("切换深浅色主题", "Toggle Dark / Light"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}L"),
                            loc.tr("切换中英文语言", "Switch Language"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}Q"),
                            loc.tr("完全退出 Preen", "Quit Preen"),
                        ))
                        .child(key_hint(
                            p,
                            "/",
                            loc.tr("聚焦搜索框", "Focus Search"),
                        ))
                        .child(key_hint(
                            p,
                            "↑↓",
                            loc.tr("切换列表选中项", "Navigate List"),
                        ))
                        .child(key_hint(
                            p,
                            "Esc",
                            loc.tr("关闭浮层或清空搜索", "Dismiss Overlay / Clear Search"),
                        )),
                ),
            )
    }

    fn render_settings_mount_pane(&self, p: &ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let policy = self.config.settings.mount_policy;
        let retention = self.config.settings.backup_retention;
        let retention_choices: [usize; 3] = [5, 10, 20];
        let active_ret_idx = retention_choices
            .iter()
            .position(|&v| v == retention)
            .unwrap_or(1);

        let retention_pills: Vec<AnyElement> = retention_choices
            .into_iter()
            .enumerate()
            .map(|(idx, count)| {
                let label = match loc {
                    UiLocale::ZhCn => format!("保留 {count} 份"),
                    UiLocale::EnUs => format!("Keep {count}"),
                };
                segmented_pill_item_sized(
                    p,
                    ("preen-retention-pill", idx),
                    label,
                    None,
                    active_ret_idx == idx,
                    None,
                    false,
                    11.0,
                    4.5,
                    12.0,
                    cx.listener(move |this, _, _, cx| {
                        this.config.settings.backup_retention = count;
                        let _ = this.config.save(&this.paths);
                        cx.notify();
                    }),
                )
            })
            .collect();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            .child(settings_page_header(
                p,
                loc.tr("技能目录与挂载策略", "Skill Directories & Mount Policy"),
                loc.tr(
                    "管理主流通用技能目录（~/.agents/skills）与自定义技能源，并配置挂载方式与滚动备份策略。",
                    "Manage universal (~/.agents/skills) and custom skill directories, mount strategy, and rolling backups.",
                ),
                None,
            ))
            .child(
                settings_section_card(p, loc.tr("内置官方 Preen 技能", "Official Preen CLI Skill"))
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
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(3.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text.to_hsla())
                                            .child(loc.tr(
                                                "Preen 官方管理技能 (~/.agents/skills/preen/SKILL.md)",
                                                "Preen Official CLI Skill (~/.agents/skills/preen/SKILL.md)",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .child(loc.tr(
                                                "让各 AI 客户端可通过 `preen --json` 查询并管理本机 Skills、MCP、Agent、额度冷却与阶段工作流。",
                                                "Enables AI coding agents to inspect & manage Skills, MCPs, Agents, Quota, and Stage Workflows via `preen --json`.",
                                            )),
                                    ),
                            )
                            .child(button(
                                "settings-install-builtin-preen-skill-btn",
                                p,
                                if self.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID) {
                                    loc.tr("重新同步内置版本", "Update Built-in Skill")
                                } else {
                                    loc.tr("安装并挂载", "Install & Enable")
                                },
                                if self.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID) {
                                    ButtonVariant::Outline
                                } else {
                                    ButtonVariant::Primary
                                },
                                ButtonSize::Small,
                                Some(if self.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID) {
                                    IconName::Refresh
                                } else {
                                    IconName::Download
                                }),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    let is_new =
                                        !this.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID);
                                    this.install_or_update_builtin_preen_skill_ui(is_new, cx);
                                }),
                            )),
                    ),
            )
            .child(
                settings_section_card(p, loc.tr("技能目录与外部源", "Skill Directories & Sources"))
                    .child(self.render_skill_sources_editor_section(p, "settings", cx)),
            )
            .child(
                settings_section_card(p, loc.tr("技能目录挂载方式", "Skill Directory Mount Mode"))
                    .child(radio_option_card(
                        p,
                        "mount-policy-symlink",
                        loc.tr("符号链接优先（推荐）", "Symlink Preferred (Recommended)"),
                        loc.tr(
                            "在客户端 skills/ 下创建指向统一仓库或外部源的软链，编辑一次多端同步；Windows 无权限时自动回退复制。",
                            "Create symlinks pointing to Preen's store or external source; falls back to atomic copy on Windows without privilege.",
                        ),
                        policy == MountPolicy::SymlinkPreferred,
                        cx.listener(|this, _, _, cx| {
                            this.config.settings.mount_policy = MountPolicy::SymlinkPreferred;
                            let _ = this.config.save(&this.paths);
                            cx.notify();
                        }),
                    ))
                    .child(radio_option_card(
                        p,
                        "mount-policy-copy",
                        loc.tr("原子目录复制", "Atomic Directory Copy"),
                        loc.tr(
                            "为目标客户端生成独立文件副本，适合跨文件系统或受限沙箱环境。",
                            "Materialize isolated directory copies for cross-filesystem or restricted sandbox setups.",
                        ),
                        policy == MountPolicy::CopyOnly,
                        cx.listener(|this, _, _, cx| {
                            this.config.settings.mount_policy = MountPolicy::CopyOnly;
                            let _ = this.config.save(&this.paths);
                            cx.notify();
                        }),
                    )),
            )
            .child(
                settings_section_card(p, loc.tr("写前滚动备份", "Rolling Pre-Write Backups"))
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
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(ui_length(3.0))
                                    .child(
                                        div()
                                            .text_size(ui_length(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text.to_hsla())
                                            .child(loc.tr("单客户端保留快照上限", "Snapshots Per Client")),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .child(loc.tr(
                                                "每次原位修改宿主配置前自动保存原文件快照，超出上限自动清理最早记录。",
                                                "Automatically snapshot native client configs before every in-place edit.",
                                            )),
                                    ),
                            )
                            .child(segmented_pill_group(
                                p,
                                "preen-retention-group",
                                active_ret_idx,
                                false,
                                retention_pills,
                            )),
                    )
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(settings_kv_row(
                        p,
                        loc.tr("默认标准技能目录", "Standard Skills Directory"),
                        self.paths.shorten_home(&self.paths.skills_store_dir()),
                        true,
                        None,
                    ))
                    .child(settings_kv_row(
                        p,
                        loc.tr("配置与元数据目录", "Config & Metadata Directory"),
                        self.paths.shorten_home(&self.paths.config_dir),
                        true,
                        None,
                    ))
                    .child(settings_kv_row(
                        p,
                        loc.tr("备份存储根目录", "Backups Directory"),
                        self.paths.shorten_home(&self.paths.backups_dir()),
                        true,
                        None,
                    )),
            )
    }

    fn render_settings_agent_paths_pane(
        &self,
        p: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let detected_set = self.detected_agent_set();
        let detected_agents: Vec<AgentId> = AgentId::ALL
            .into_iter()
            .filter(|a| detected_set.contains(a))
            .collect();
        let undetected_agents: Vec<AgentId> = AgentId::ALL
            .into_iter()
            .filter(|a| !detected_set.contains(a))
            .collect();

        let render_agent_card = |agent: AgentId, cx: &mut Context<Self>| -> gpui::Div {
            let adapter = adapter_for(agent);
            let cfg_path = adapter.config_path(&self.paths);
            let skills_dir = adapter.skills_dir(&self.paths);
            let cfg_raw = cfg_path.display().to_string();
            let latest_bak = self.runtime.agent_latest_backups.get(&agent);
            let summary = self
                .runtime
                .scan_report
                .agents
                .iter()
                .find(|s| s.agent == agent);
            let drift_cnt = summary
                .map(|s| s.drifted_skills.len() + s.drifted_mcps.len())
                .unwrap_or(0);
            let parse_err = summary.and_then(|s| s.parse_error.clone());

            let copy_cfg = button(
                SharedString::from(format!("copy-agent-cfg-{}", agent.as_str())),
                p,
                loc.tr("复制", "Copy"),
                ButtonVariant::Outline,
                ButtonSize::Small,
                Some(IconName::Copy),
                false,
                false,
                None,
                cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cfg_raw.clone()));
                    let msg = this
                        .ui_prefs
                        .locale
                        .tr("已复制配置文件路径", "Copied config file path");
                    this.show_toast_toned(msg, ToastTone::Info, cx);
                }),
            )
            .into_any_element();

            let skills_row = match skills_dir {
                Some(ref dir) => {
                    let skills_raw = dir.display().to_string();
                    let copy_skills = button(
                        SharedString::from(format!("copy-agent-skills-{}", agent.as_str())),
                        p,
                        loc.tr("复制", "Copy"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Copy),
                        false,
                        false,
                        None,
                        cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(skills_raw.clone()));
                            let msg = this
                                .ui_prefs
                                .locale
                                .tr("已复制技能目录路径", "Copied skills folder path");
                            this.show_toast_toned(msg, ToastTone::Info, cx);
                        }),
                    )
                    .into_any_element();
                    settings_kv_row(
                        p,
                        loc.tr("Skills 挂载目录", "Skills Directory"),
                        self.paths.shorten_home(dir),
                        true,
                        Some(copy_skills),
                    )
                }
                None => settings_kv_row(
                    p,
                    loc.tr("Skills 支持", "Skills Support"),
                    loc.tr(
                        "仅支持 MCP（无本地 Skills 目录）",
                        "MCP Only (no native Skills dir)",
                    ),
                    false,
                    None,
                ),
            };

            let backup_label = match &latest_bak {
                Some(info) => match loc {
                    UiLocale::ZhCn => format!("最近快照：{}", info.timestamp_label),
                    UiLocale::EnUs => format!("Latest snapshot: {}", info.timestamp_label),
                },
                None => loc
                    .tr(
                        "暂无快照（尚未修改过该配置）",
                        "No snapshot yet (unmodified)",
                    )
                    .to_string(),
            };
            let has_bak = latest_bak.is_some();
            let restore_btn = button(
                SharedString::from(format!("restore-agent-bak-{}", agent.as_str())),
                p,
                loc.tr("恢复最近备份", "Restore Latest"),
                ButtonVariant::Outline,
                ButtonSize::Small,
                Some(IconName::History),
                false,
                !has_bak,
                None,
                cx.listener(move |this, _, _, cx| {
                    this.restore_agent_latest_backup(agent, cx);
                }),
            )
            .into_any_element();

            let mut card = settings_section_card(p, agent.display_name());
            if let Some(err) = parse_err {
                card = card.child(
                    div()
                        .px(ui_length(10.0))
                        .py(ui_length(7.0))
                        .rounded(ui_length(7.0))
                        .bg(p.danger.alpha(0.10))
                        .border_1()
                        .border_color(p.danger.alpha(0.30).to_hsla())
                        .flex()
                        .items_center()
                        .gap(ui_length(6.0))
                        .child(status_dot(p.danger, None, false))
                        .child(
                            div()
                                .text_size(ui_length(11.5))
                                .text_color(p.danger.to_hsla())
                                .child(format!(
                                    "{}: {err}",
                                    loc.tr(
                                        "配置解析异常（已跳过写入）",
                                        "Parse error (write skipped)"
                                    )
                                )),
                        ),
                );
            } else if drift_cnt > 0 {
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(ui_length(6.0))
                        .child(status_dot(p.warning, None, false))
                        .child(
                            div()
                                .text_size(ui_length(11.5))
                                .text_color(p.warning.to_hsla())
                                .child(match loc {
                                    UiLocale::ZhCn => {
                                        format!("检测到 {drift_cnt} 项配置偏移，可使用一键同步修复")
                                    }
                                    UiLocale::EnUs => {
                                        format!("{drift_cnt} drifted items detected — repair with Quick Sync")
                                    }
                                }),
                        ),
                );
            }
            card.child(settings_kv_row(
                p,
                loc.tr("MCP 配置文件", "MCP Config File"),
                self.paths.shorten_home(&cfg_path),
                true,
                Some(copy_cfg),
            ))
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(skills_row)
            .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
            .child(settings_kv_row(
                p,
                loc.tr("配置快照状态", "Backup Status"),
                backup_label,
                false,
                Some(restore_btn),
            ))
        };

        let mut container = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(16.0))
            .child(settings_page_header(
                p,
                loc.tr("客户端路径与备份恢复", "Client Paths & Snapshot Recovery"),
                loc.tr(
                    "优先展示本机已检出客户端的配置文件、技能路径与配置健康状态，支持随时从最近快照一键恢复。",
                    "Inspect native configs, skill paths, and health across all 16 AI clients, with 1-click snapshot rollback.",
                ),
                None,
            ));

        for agent in detected_agents {
            container = container.child(render_agent_card(agent, cx));
        }

        if !undetected_agents.is_empty() {
            let show_other = self.runtime.show_undetected_agents;
            let other_cnt = undetected_agents.len();
            let toggle_label = match (loc, show_other) {
                (UiLocale::ZhCn, false) => format!("展开其余 {other_cnt} 个未检出客户端路径"),
                (UiLocale::ZhCn, true) => format!("收起 {other_cnt} 个未检出客户端路径"),
                (UiLocale::EnUs, false) => format!("Show {other_cnt} undetected client paths"),
                (UiLocale::EnUs, true) => format!("Hide {other_cnt} undetected client paths"),
            };

            let mut other_col = div().w_full().flex().flex_col().gap(ui_length(14.0));
            for agent in undetected_agents {
                other_col = other_col.child(render_agent_card(agent, cx));
            }

            container = container
                .child(div().w_full().flex().justify_start().child(button(
                    "settings-toggle-undetected-paths",
                    p,
                    toggle_label,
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
                        this.runtime.show_undetected_agents = !this.runtime.show_undetected_agents;
                        cx.notify();
                    }),
                )))
                .child(animated_collapse(
                    "settings-undetected-paths-collapse",
                    show_other,
                    DURATION_FAST,
                    other_col,
                ));
        }

        container
    }

    fn render_settings_updates_pane(&self, p: &ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let loc = self.ui_prefs.locale;
        let snap = self.updater.snapshot();
        let is_checking = snap.phase == UpdatePhase::Checking;
        let is_busy = matches!(
            snap.phase,
            UpdatePhase::Checking
                | UpdatePhase::Downloading
                | UpdatePhase::Verifying
                | UpdatePhase::Installing
        );

        let phase_text = match snap.phase {
            UpdatePhase::Idle => snap
                .message
                .as_deref()
                .map(|m| localize_updater_message(m, loc))
                .unwrap_or_else(|| {
                    loc.tr(
                        "点击「检查更新」查询 GitHub Releases 最新正式版本。",
                        "Click Check for Updates to query GitHub Releases.",
                    )
                    .to_string()
                }),
            UpdatePhase::Checking => loc
                .tr(
                    "正在连接 GitHub Releases 检查更新…",
                    "Querying GitHub Releases…",
                )
                .to_string(),
            UpdatePhase::Available => match &snap.target_version {
                Some(v) if !snap.supported => match loc {
                    UiLocale::ZhCn => {
                        format!("发现新版本 v{v}，请前往 GitHub Releases 下载升级。")
                    }
                    UiLocale::EnUs => {
                        format!(
                            "New release v{v} available — download the update package from GitHub Releases."
                        )
                    }
                },
                Some(v) => match loc {
                    UiLocale::ZhCn => format!("发现新版本 v{v}，校验通过后可安全升级。"),
                    UiLocale::EnUs => format!("New release v{v} is available."),
                },
                None => loc
                    .tr("发现可用新版本。", "New release available.")
                    .to_string(),
            },
            UpdatePhase::Downloading => {
                let dl = snap.downloaded_bytes.unwrap_or(0);
                let total = snap.total_bytes.unwrap_or(0);
                if total > 0 {
                    format!(
                        "{} {} / {}",
                        loc.tr("正在下载发行包：", "Downloading release:"),
                        format_bytes(dl),
                        format_bytes(total)
                    )
                } else {
                    loc.tr("正在下载发行包…", "Downloading release…")
                        .to_string()
                }
            }
            UpdatePhase::Verifying => loc
                .tr("正在校验 SHA-256 签名摘要…", "Verifying SHA-256 digest…")
                .to_string(),
            UpdatePhase::Installing => loc
                .tr("正在原子替换安装新版本…", "Installing update atomically…")
                .to_string(),
            UpdatePhase::ReadyToRestart => loc
                .tr(
                    "新版本已安装就绪，点击「立即重启」切换到新版桌面。",
                    "Update installed! Click Restart Now to launch the new build.",
                )
                .to_string(),
            UpdatePhase::Failed => snap
                .message
                .as_deref()
                .map(|m| localize_updater_message(m, loc))
                .unwrap_or_else(|| {
                    loc.tr("检查或下载更新失败", "Update check or download failed")
                        .to_string()
                }),
        };

        let open_releases_btn = button(
            "preen-open-github-releases",
            p,
            "GitHub Releases",
            ButtonVariant::Outline,
            ButtonSize::Small,
            Some(IconName::Globe),
            false,
            false,
            None,
            cx.listener(|this, _, _, cx| {
                this.open_url_in_browser(RELEASES_PAGE, cx);
            }),
        );

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            .child(settings_page_header(
                p,
                loc.tr("软件更新", "Software Updates"),
                loc.tr(
                    "连接 izhimu/Preen 官方 GitHub Releases 检查正式版本，支持 SHA-256 完整性校验与应用内平滑自更新。",
                    "Check official izhimu/Preen GitHub Releases with SHA-256 verification and atomic self-update.",
                ),
                None,
            ))
            .child(
                settings_section_card(p, loc.tr("版本状态", "Release Status"))
                    .child(settings_kv_row(
                        p,
                        loc.tr("当前运行版本", "Current Version"),
                        format!("Preen v{}", snap.current_version),
                        true,
                        None,
                    ))
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(settings_kv_row(
                        p,
                        loc.tr("最新正式版本", "Latest Release"),
                        snap.target_version
                            .as_ref()
                            .map(|v| format!("v{v}"))
                            .unwrap_or_else(|| "—".to_string()),
                        true,
                        None,
                    ))
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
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
                                    .min_w_0()
                                    .text_size(ui_length(12.0))
                                    .text_color(if snap.phase == UpdatePhase::Failed {
                                        p.danger.to_hsla()
                                    } else {
                                        p.muted.to_hsla()
                                    })
                                    .child(phase_text),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(ui_length(8.0))
                                    .when(snap.phase == UpdatePhase::Downloading, |row| {
                                        row.child(button(
                                            "preen-update-cancel-btn",
                                            p,
                                            loc.tr("取消", "Cancel"),
                                            ButtonVariant::Outline,
                                            ButtonSize::Small,
                                            None,
                                            false,
                                            false,
                                            None,
                                            cx.listener(|this, _, _, cx| {
                                                let _ = this.updater.cancel();
                                                cx.notify();
                                            }),
                                        ))
                                    })
                                    .when(
                                        snap.phase == UpdatePhase::Available && snap.supported,
                                        |row| {
                                            row.child(button(
                                                "preen-update-install-btn",
                                                p,
                                                loc.tr("下载并安装", "Download & Install"),
                                                ButtonVariant::Primary,
                                                ButtonSize::Small,
                                                Some(IconName::Download),
                                                false,
                                                false,
                                                None,
                                                cx.listener(|this, _, _, cx| {
                                                    this.trigger_update_install(cx);
                                                }),
                                            ))
                                        },
                                    )
                                    .when(snap.phase == UpdatePhase::ReadyToRestart, |row| {
                                        row.child(button(
                                            "preen-update-restart-btn",
                                            p,
                                            loc.tr("立即重启", "Restart Now"),
                                            ButtonVariant::Primary,
                                            ButtonSize::Small,
                                            Some(IconName::Refresh),
                                            false,
                                            false,
                                            None,
                                            cx.listener(|this, _, window, cx| {
                                                this.trigger_update_restart(window, cx);
                                            }),
                                        ))
                                    })
                                    .child(button_with_spinner(
                                        "preen-update-check-btn",
                                        p,
                                        if is_checking {
                                            loc.tr("检查中…", "Checking…")
                                        } else {
                                            loc.tr("检查更新", "Check for Updates")
                                        },
                                        if snap.phase == UpdatePhase::Available && snap.supported
                                            || snap.phase == UpdatePhase::ReadyToRestart
                                        {
                                            ButtonVariant::Outline
                                        } else {
                                            ButtonVariant::Primary
                                        },
                                        ButtonSize::Small,
                                        Some(IconName::Refresh),
                                        is_checking,
                                        false,
                                        is_busy,
                                        None,
                                        cx.listener(|this, _, _, cx| {
                                            this.trigger_update_check(cx);
                                        }),
                                    ))
                                    .child(open_releases_btn),
                            ),
                    ),
            )
    }
}

/// Translates known Chinese status/error messages emitted by `crate::update` into natural English
/// when `UiLocale::EnUs` is active, keeping Chinese messages intact under `UiLocale::ZhCn`.
pub(super) fn localize_updater_message(raw: &str, loc: UiLocale) -> String {
    crate::i18n::localize_updater_message(raw, loc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_messages_localize_cleanly_for_en_us() {
        let samples = [
            "当前已是最新版本。",
            "暂无正式发行版。",
            "已发布 v0.2.0，请从 GitHub Releases 下载适用发行包。",
            "当前为本地源码构建，发布包安装后支持应用内自动替换更新",
            "GitHub 暂时限制了更新查询，请稍后重试",
            "无法连接 GitHub Releases: dns error",
            "GitHub 更新查询返回 HTTP 503 Service Unavailable",
        ];
        for sample in samples {
            assert_eq!(localize_updater_message(sample, UiLocale::ZhCn), sample);
            let en = localize_updater_message(sample, UiLocale::EnUs);
            assert!(
                !en.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
                "unexpected CJK leaked in EN updater message for `{sample}`: `{en}`"
            );
            assert!(!en.is_empty());
        }
    }
}
