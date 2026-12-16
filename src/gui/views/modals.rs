//! All overlays for Preen: the unified `920x640px` Quaker-style Master-Detail Settings Workbench
//! (`settings_workbench_modal` with 4 categories including Bilingual switch & Software Updates),
//! single-Agent batch toggle drawer, 3-mode Skill local/Git/create modal, Skill metadata edit
//! modal, MCP server add/edit modal, and danger confirmation alert dialogs.

use std::path::Path;

use gpui::{
    AnyElement, ClipboardItem, Context, Corners, FontWeight, PathPromptOptions, Pixels,
    SharedString, div, prelude::*, px,
};
use perch_ui::{
    IconName, ThemeDescriptor, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, SettingsWorkbenchFooter, ToggleBadgeTone, alert_dialog_overlay,
        button, button_with_spinner, ergonomic_switch_tile, key_hint, modal_overlay,
        radio_option_card, segmented_pill_group, segmented_pill_item_sized, settings_kv_row,
        settings_nav_item, settings_page_header, settings_section_card, settings_workbench_modal,
        theme_swatch_card, toggle_option_card,
    },
    motion::{
        DURATION_FAST, animated_enter, ease_out_cubic, env_reduce_motion, is_reduced, lerp_px,
        set_reduced,
    },
    ui_length,
};

use crate::{
    adapters::adapter_for,
    core::model::{AgentId, McpTransport, MountPolicy},
    gui::{
        shell::{compositor_supports_window_blur, refresh_compositor_window_blur_support},
        state::{ActiveModal, SettingsCategory, SkillModalMode, UiLocale, ZOOM_RANGE},
        theme::{PreenTheme, ThemeFilter},
        views::{PreenAppView, mod_shortcut_prefix},
    },
    update::{RELEASES_PAGE, UpdatePhase, format_bytes},
};

impl PreenAppView {
    pub(super) fn render_active_modal(
        &self,
        p: &ThemePalette,
        modal: &ActiveModal,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match modal {
            ActiveModal::Settings => {
                self.render_settings_workbench(p, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::AgentBatch(agent) => {
                self.render_agent_batch_modal(p, *agent, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::SkillCreateOrImport => {
                self.render_skill_modal(p, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::SkillEditMeta { skill_id } => {
                self.render_skill_edit_meta_modal(p, skill_id, progress, interactive, scrim_corners, cx)
            }
            ActiveModal::McpEditor { editing_id } => self.render_mcp_editor_modal(
                p,
                editing_id.as_deref(),
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::ConfirmDeleteSkill { skill_id } => self.render_confirm_delete_skill(
                p,
                skill_id,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
            ActiveModal::ConfirmDeleteMcp { server_id } => self.render_confirm_delete_mcp(
                p,
                server_id,
                progress,
                interactive,
                scrim_corners,
                cx,
            ),
        }
    }

    fn render_settings_workbench(
        &self,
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
                loc.tr("外观与交互", "Appearance"),
                None,
            ),
            (
                SettingsCategory::MountAndBackup,
                IconName::Sliders,
                loc.tr("挂载与备份", "Mount & Backup"),
                None,
            ),
            (
                SettingsCategory::AgentPaths,
                IconName::Activity,
                loc.tr("客户端与恢复", "Clients & Recovery"),
                None,
            ),
            (
                SettingsCategory::Updates,
                IconName::Download,
                loc.tr("软件更新", "Updates"),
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
                UiLocale::ZhCn => format!("{detected_cnt}/{} 客户端就绪", AgentId::ALL.len()).into(),
                UiLocale::EnUs => format!("{detected_cnt}/{} clients ready", AgentId::ALL.len()).into(),
            },
            summary_text: match loc {
                UiLocale::ZhCn => format!("{total_assets} 项资产").into(),
                UiLocale::EnUs => format!("{total_assets} assets").into(),
            },
            version_text: format!("Preen v{}", env!("CARGO_PKG_VERSION")).into(),
        };

        let raw_pane = match cat {
            SettingsCategory::Appearance => self.render_settings_appearance_pane(p, cx),
            SettingsCategory::MountAndBackup => self.render_settings_mount_pane(p, cx),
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

        settings_workbench_modal(
            p,
            "preen-settings-workbench",
            loc.tr("软件设置", "Settings"),
            loc.tr(
                "管理紫晶工作台外观、中英语言、界面缩放、技能软链策略与版本升级",
                "Manage Amethyst workbench theme, language, UI zoom, skill mount policy, and updates",
            ),
            "PREFERENCES",
            cat.index(),
            nav_items,
            footer,
            animated_pane,
            None,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_settings_appearance_pane(
        &self,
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

        let filter_pills: Vec<AnyElement> = ThemeFilter::ALL
            .into_iter()
            .map(|f| {
                segmented_pill_item_sized(
                    p,
                    ("preen-theme-filter", f.index()),
                    f.label(),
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

        let filtered: Vec<PreenTheme> = PreenTheme::ALL
            .into_iter()
            .filter(|cand| filter.matches(*cand))
            .collect();

        let mut theme_grid = div().w_full().flex().flex_col().gap(ui_length(10.0));
        for pair in filtered.chunks(2) {
            let mut row = div().w_full().flex().gap(ui_length(10.0));
            for &cand in pair {
                let swatch_p = cand.palette();
                let default_badge =
                    (cand == PreenTheme::PreenDark).then(|| loc.tr("默认", "Default").into());
                row = row.child(theme_swatch_card(
                    p,
                    ("preen-theme-swatch", cand as usize),
                    &swatch_p,
                    cand.name(),
                    cand.subtitle(),
                    default_badge,
                    cand == active_theme,
                    cx.listener(move |this, _, _, cx| {
                        this.apply_theme(cand, cx);
                    }),
                ));
            }
            if pair.len() == 1 {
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
                    "管理界面主题、显示语言、全局缩放、合成器背景高斯模糊、界面动效与键盘快捷键。",
                    "Manage workbench theme, language, global zoom, compositor backdrop blur, motion, and shortcuts.",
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
                                        "提供 10 套工作台主题，默认采用紫晶深色 / 凝脂紫晶浅色（Amethyst）配方，切换后立即生效。",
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
                                    .child(format!(
                                        "{}：{}（{}）",
                                        loc.tr("当前主题", "Current"),
                                        active_theme.name(),
                                        active_theme.subtitle()
                                    )),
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
                settings_section_card(p, loc.tr("语言、缩放与窗口动效", "Language, Zoom & Motion"))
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
                                                "实时切换工作台导航、详情页与设置文案语言。",
                                                "Switch workbench navigation, detail panes, and settings language live.",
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
                                                "基于 16px 动态基准调整界面字号与控件密度（85% – 125%）。",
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
                                this.show_toast(msg, cx);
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
                            format!("{mod_prefix},"),
                            loc.tr("打开或关闭软件设置", "Toggle Settings"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}1..3"),
                            loc.tr("切换总览 / Skills / MCP", "Switch Overview / Skills / MCP"),
                        ))
                        .child(key_hint(
                            p,
                            format!("{mod_prefix}D"),
                            loc.tr("切换深浅色主题", "Toggle Dark / Light"),
                        ))
                        .child(key_hint(
                            p,
                            "/",
                            loc.tr("聚焦当前视图搜索框", "Focus Search"),
                        ))
                        .child(key_hint(p, "Tab", loc.tr("键盘焦点导航", "Focus Navigation")))
                        .child(key_hint(
                            p,
                            "Esc",
                            loc.tr("关闭弹窗或清空搜索", "Dismiss Modal / Clear Search"),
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
                loc.tr("挂载与备份策略", "Mount & Backup Policy"),
                loc.tr(
                    "配置技能目录向各客户端挂载的文件系统方式，以及修改宿主配置前的滚动快照保留份数。",
                    "Choose how Skills mount into client directories and how many rolling config backups are kept.",
                ),
                None,
            ))
            .child(
                settings_section_card(p, loc.tr("技能目录挂载方式", "Skill Directory Mount Mode"))
                    .child(radio_option_card(
                        p,
                        "mount-policy-symlink",
                        loc.tr("符号链接优先（推荐）", "Symlink Preferred (Recommended)"),
                        loc.tr(
                            "在客户端 skills/ 下创建指向统一仓库的软链，编辑一次多端同步；Windows 无权限时自动回退复制。",
                            "Create symlinks pointing to Preen's unified store; falls back to atomic copy on Windows without privilege.",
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
                        loc.tr("备份存储根目录", "Backups Directory"),
                        self.paths.shorten_home(&self.paths.backups_dir()),
                        true,
                        None,
                    ))
                    .child(settings_kv_row(
                        p,
                        loc.tr("统一技能仓库目录", "Unified Skills Store"),
                        self.paths.shorten_home(&self.paths.skills_store_dir()),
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
        let mut container = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            .child(settings_page_header(
                p,
                loc.tr("客户端路径与备份恢复", "Client Paths & Snapshot Recovery"),
                loc.tr(
                    "检视本机 7 大 AI 客户端的原生配置文件与技能目录路径，支持随时从最近一次写前快照一键恢复。",
                    "Inspect native config and skills paths across all 7 AI clients and restore the latest pre-write backup anytime.",
                ),
                None,
            ));

        for agent in AgentId::ALL {
            let adapter = adapter_for(agent);
            let cfg_path = adapter.config_path(&self.paths);
            let skills_dir = adapter.skills_dir(&self.paths);
            let cfg_raw = cfg_path.display().to_string();
            let skills_raw = skills_dir.display().to_string();
            let latest_bak = adapter.latest_backup(&self.paths);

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
                    this.show_toast(msg, cx);
                }),
            )
            .into_any_element();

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
                    this.show_toast(msg, cx);
                }),
            )
            .into_any_element();

            let backup_label = match &latest_bak {
                Some(info) => match loc {
                    UiLocale::ZhCn => format!("最近快照：{}", info.timestamp_label),
                    UiLocale::EnUs => format!("Latest snapshot: {}", info.timestamp_label),
                },
                None => loc
                    .tr("暂无快照（尚未修改过该配置）", "No snapshot yet (unmodified)")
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

            container = container.child(
                settings_section_card(p, agent.display_name())
                    .child(settings_kv_row(
                        p,
                        loc.tr("MCP 配置文件", "MCP Config File"),
                        self.paths.shorten_home(&cfg_path),
                        true,
                        Some(copy_cfg),
                    ))
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(settings_kv_row(
                        p,
                        loc.tr("Skills 挂载目录", "Skills Directory"),
                        self.paths.shorten_home(&skills_dir),
                        true,
                        Some(copy_skills),
                    ))
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(settings_kv_row(
                        p,
                        loc.tr("配置快照状态", "Backup Status"),
                        backup_label,
                        false,
                        Some(restore_btn),
                    )),
            );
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
                .clone()
                .unwrap_or_else(|| loc.tr("点击「检查更新」查询 GitHub Releases 最新正式版本。", "Click Check for Updates to query GitHub Releases.").to_string()),
            UpdatePhase::Checking => loc.tr("正在连接 GitHub Releases 检查更新…", "Querying GitHub Releases…").to_string(),
            UpdatePhase::Available => match &snap.target_version {
                Some(v) => match loc {
                    UiLocale::ZhCn => format!("发现新版本 v{v}，校验通过后可安全升级。"),
                    UiLocale::EnUs => format!("New release v{v} is available."),
                },
                None => loc.tr("发现可用新版本。", "New release available.").to_string(),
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
                    loc.tr("正在下载发行包…", "Downloading release…").to_string()
                }
            }
            UpdatePhase::Verifying => loc.tr("正在校验 SHA-256 签名摘要…", "Verifying SHA-256 digest…").to_string(),
            UpdatePhase::Installing => loc.tr("正在原子替换安装新版本…", "Installing update atomically…").to_string(),
            UpdatePhase::ReadyToRestart => loc.tr("新版本已安装就绪，点击「立即重启」切换到新版桌面。", "Update installed! Click Restart Now to launch the new build.").to_string(),
            UpdatePhase::Failed => snap
                .message
                .clone()
                .unwrap_or_else(|| loc.tr("检查或下载更新失败", "Update check or download failed").to_string()),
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

    fn render_agent_batch_modal(
        &self,
        p: &ThemePalette,
        agent: AgentId,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let mut skill_tiles: Vec<AnyElement> = Vec::new();
        for (sid, entry) in &self.config.skills {
            let is_on = entry.agents.contains(&agent);
            let sid_click = sid.clone();
            let sub = entry
                .description
                .clone()
                .unwrap_or_else(|| loc.tr("本地 SKILL.md 技能包", "Local SKILL.md package").to_string());
            skill_tiles.push(
                ergonomic_switch_tile(
                    p,
                    SharedString::from(format!("batch-skill-tile-{agent}-{sid}")),
                    is_on,
                    false,
                    sid.clone(),
                    sub,
                    None,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_skill_on_agent(&sid_click, agent, !is_on, cx);
                    }),
                )
                .into_any_element(),
            );
        }

        let mut mcp_tiles: Vec<AnyElement> = Vec::new();
        for (mid, entry) in &self.config.mcp_servers {
            let is_on = entry.agents.contains(&agent);
            let mid_click = mid.clone();
            let sub = format!(
                "{} · {}",
                entry.transport.display_label(),
                entry.endpoint_summary()
            );
            mcp_tiles.push(
                ergonomic_switch_tile(
                    p,
                    SharedString::from(format!("batch-mcp-tile-{agent}-{mid}")),
                    is_on,
                    false,
                    mid.clone(),
                    sub,
                    None,
                    cx.listener(move |this, _, _, cx| {
                        this.toggle_mcp_on_agent(&mid_click, agent, !is_on, cx);
                    }),
                )
                .into_any_element(),
            );
        }

        let intro = match loc {
            UiLocale::ZhCn => format!(
                "针对 {}（{}）即时开关托管资产，切换后无需二次确认立即生效。",
                agent.display_name(),
                agent.subtitle()
            ),
            UiLocale::EnUs => format!(
                "Toggle managed assets on {} ({}) immediately in-place.",
                agent.display_name(),
                agent.subtitle()
            ),
        };

        let body = div()
            .id("agent-batch-modal-scroll")
            .w_full()
            .max_h(ui_length(460.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(ui_length(14.0))
            .child(
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.muted.to_hsla())
                    .child(intro),
            )
            .child(
                div()
                    .text_size(ui_length(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text.to_hsla())
                    .child(format!("Skills ({})", skill_tiles.len())),
            )
            .child(if skill_tiles.is_empty() {
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.subtle_text.to_hsla())
                    .child(loc.tr("暂无已纳管的 Skills", "No managed Skills yet"))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(ui_length(8.0))
                    .children(skill_tiles)
                    .into_any_element()
            })
            .child(
                div()
                    .pt(ui_length(4.0))
                    .text_size(ui_length(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text.to_hsla())
                    .child(format!("{} ({})", loc.tr("MCP 服务", "MCP Servers"), mcp_tiles.len())),
            )
            .child(if mcp_tiles.is_empty() {
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.subtle_text.to_hsla())
                    .child(loc.tr("暂无已纳管的 MCP 服务", "No managed MCP servers yet"))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(ui_length(8.0))
                    .children(mcp_tiles)
                    .into_any_element()
            });

        let modal_title = match loc {
            UiLocale::ZhCn => format!("{} · 配置启停", agent.display_name()),
            UiLocale::EnUs => format!("{} · Configure Assets", agent.display_name()),
        };

        modal_overlay(
            p,
            "modal-agent-batch",
            modal_title,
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

    fn render_skill_modal(
        &self,
        p: &ThemePalette,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let mode = self.runtime.skill_modal_mode;
        let busy_git = self.runtime.submitting_git_import;
        let mode_pills = vec![
            segmented_pill_item_sized(
                p,
                "skill-mode-import",
                loc.tr("本地目录", "Local Folder"),
                Some(IconName::FolderOpen),
                mode == SkillModalMode::ImportLocal,
                None,
                true,
                10.0,
                5.5,
                12.2,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::ImportLocal;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
            segmented_pill_item_sized(
                p,
                "skill-mode-git",
                loc.tr("Git / GitHub", "Git / GitHub"),
                Some(IconName::Globe),
                mode == SkillModalMode::ImportGit,
                None,
                true,
                10.0,
                5.5,
                12.2,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::ImportGit;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
            segmented_pill_item_sized(
                p,
                "skill-mode-create",
                loc.tr("新建模板", "New Template"),
                Some(IconName::Plus),
                mode == SkillModalMode::CreateNew,
                None,
                true,
                10.0,
                5.5,
                12.2,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::CreateNew;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
        ];

        let submit_label = match mode {
            SkillModalMode::ImportLocal => loc.tr("导入入库", "Import Skill"),
            SkillModalMode::ImportGit => {
                if busy_git {
                    loc.tr("正在拉取…", "Cloning…")
                } else {
                    loc.tr("拉取入库", "Clone & Import")
                }
            }
            SkillModalMode::CreateNew => loc.tr("创建技能", "Create Skill"),
        };

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(segmented_pill_group(
                p,
                "skill-modal-mode-group",
                mode.index(),
                true,
                mode_pills,
            ))
            .when(mode == SkillModalMode::ImportLocal, |col| {
                col.child(form_field(
                    p,
                    loc.tr("包含 SKILL.md 的本地目录路径", "Local folder containing SKILL.md"),
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(ui_length(8.0))
                        .child(div().flex_1().min_w_0().child(self.skill_path_input.clone()))
                        .child(button(
                            "skill-browse-dir-btn",
                            p,
                            loc.tr("浏览…", "Browse…"),
                            ButtonVariant::Outline,
                            ButtonSize::Normal,
                            Some(IconName::Folder),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                let prompt_title = this
                                    .ui_prefs
                                    .locale
                                    .tr("选择包含 SKILL.md 的技能目录", "Select Skill Folder");
                                let rx = cx.prompt_for_paths(PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some(prompt_title.into()),
                                });
                                cx.spawn(async move |view, cx| {
                                    if let Ok(Ok(Some(mut paths))) = rx.await
                                        && let Some(chosen) = paths.pop()
                                    {
                                        let _ = view.update(cx, |this, cx| {
                                            let path_str = chosen.display().to_string();
                                            this.skill_path_input.update(cx, |inp, cx| {
                                                inp.set_text(&path_str, cx);
                                            });
                                            if Path::new(&chosen).join("SKILL.md").is_file() {
                                                this.runtime.modal_error = None;
                                            }
                                            cx.notify();
                                        });
                                    }
                                })
                                .detach();
                            }),
                        )),
                ))
                .child(form_field(
                    p,
                    loc.tr(
                        "自定义技能 ID（可选，留空自动从 SKILL.md 或目录名推导）",
                        "Custom Skill ID (optional, auto-derived when empty)",
                    ),
                    self.skill_id_input.clone(),
                ))
            })
            .when(mode == SkillModalMode::ImportGit, |col| {
                col.child(form_field(
                    p,
                    loc.tr(
                        "Git 仓库地址或 GitHub 子目录 URL（如 https://github.com/owner/repo/tree/main/skills/foo）",
                        "Git URL or GitHub tree URL (e.g. https://github.com/owner/repo/tree/main/skills/foo)",
                    ),
                    self.skill_git_url_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr(
                        "仓库内子目录路径（可选，粘贴 GitHub tree URL 时自动识别）",
                        "Subpath inside repository (optional, auto-parsed from GitHub tree URLs)",
                    ),
                    self.skill_git_subpath_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr("自定义技能 ID（可选）", "Custom Skill ID (optional)"),
                    self.skill_id_input.clone(),
                ))
            })
            .when(mode == SkillModalMode::CreateNew, |col| {
                col.child(form_field(
                    p,
                    loc.tr(
                        "技能 ID（英文、数字与连字符，如 rust-gpui-craft）",
                        "Skill ID (slug, e.g. rust-gpui-craft)",
                    ),
                    self.skill_id_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr("一句话用途简介", "One-line summary"),
                    self.skill_desc_input.clone(),
                ))
            })
            .child(form_field(
                p,
                loc.tr(
                    "标签（可选，使用逗号分隔，如 rust, gpui）",
                    "Tags (optional, comma-separated, e.g. rust, gpui)",
                ),
                self.skill_tags_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(
                div()
                    .w_full()
                    .pt(ui_length(4.0))
                    .flex()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "skill-modal-cancel",
                        p,
                        loc.tr("取消", "Cancel"),
                        ButtonVariant::Outline,
                        ButtonSize::Normal,
                        None,
                        false,
                        busy_git,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.close_modal(window, cx);
                        }),
                    ))
                    .child(button_with_spinner(
                        "skill-modal-submit",
                        p,
                        submit_label,
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        busy_git,
                        false,
                        busy_git,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_skill_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-skill-create-import",
            loc.tr("添加 Skill", "Add Skill"),
            body,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                if !this.runtime.submitting_git_import {
                    this.close_modal(window, cx);
                }
            }),
        )
        .into_any_element()
    }

    fn render_skill_edit_meta_modal(
        &self,
        p: &ThemePalette,
        skill_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let sid = skill_id.to_owned();
        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(form_field(
                p,
                loc.tr("用途简介（展示在技能列表第二行）", "Summary (shown on list row)"),
                self.skill_desc_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("标签（以逗号分隔）", "Tags (comma-separated)"),
                self.skill_tags_input.clone(),
            ))
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(
                div()
                    .w_full()
                    .pt(ui_length(4.0))
                    .flex()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "skill-edit-meta-cancel",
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
                        "skill-edit-meta-save",
                        p,
                        loc.tr("保存", "Save"),
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(move |this, _, window, cx| {
                            this.submit_skill_edit_meta(&sid, window, cx);
                        }),
                    )),
            );

        let title = match loc {
            UiLocale::ZhCn => format!("编辑技能 `{skill_id}`"),
            UiLocale::EnUs => format!("Edit Skill `{skill_id}`"),
        };

        modal_overlay(
            p,
            "modal-skill-edit-meta",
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

    fn render_mcp_editor_modal(
        &self,
        p: &ThemePalette,
        editing_id: Option<&str>,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let transport = self.runtime.mcp_modal_transport;
        let transport_idx = match transport {
            McpTransport::Stdio => 0,
            McpTransport::Http => 1,
            McpTransport::Sse => 2,
        };
        let transport_pills = [
            (McpTransport::Stdio, "Stdio", 0usize),
            (McpTransport::Http, "Streamable HTTP", 1usize),
            (McpTransport::Sse, "HTTP SSE", 2usize),
        ]
        .into_iter()
        .map(|(tr_val, label, idx)| {
            segmented_pill_item_sized(
                p,
                ("mcp-tr-pill", idx),
                label,
                None,
                transport == tr_val,
                None,
                true,
                10.0,
                5.5,
                12.5,
                cx.listener(move |this, _, _, cx| {
                    this.runtime.mcp_modal_transport = tr_val;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            )
        })
        .collect();

        let is_edit = editing_id.is_some();
        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(form_field(
                p,
                loc.tr(
                    "服务标识名称（写入各客户端 mcpServers 的键名）",
                    "Server ID (key written into client MCP configs)",
                ),
                self.mcp_id_input.clone(),
            ))
            .child(form_field(
                p,
                loc.tr("传输协议", "Transport Protocol"),
                segmented_pill_group(
                    p,
                    "mcp-modal-transport-group",
                    transport_idx,
                    true,
                    transport_pills,
                ),
            ))
            .when(transport == McpTransport::Stdio, |col| {
                col.child(form_field(
                    p,
                    loc.tr("启动命令（如 npx、uvx 或二进制路径）", "Command (e.g. npx, uvx, or binary path)"),
                    self.mcp_command_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr(
                        "启动参数（以空格分隔，如 -y @modelcontextprotocol/server-filesystem /path）",
                        "Arguments (space-separated)",
                    ),
                    self.mcp_args_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr(
                        "环境变量（可选，多对以分号分隔，如 KEY=VAL; API_TOKEN=${env:MY_TOKEN}）",
                        "Environment variables (optional, semicolon-separated KEY=VAL)",
                    ),
                    self.mcp_secret_kv_input.clone(),
                ))
            })
            .when(transport != McpTransport::Stdio, |col| {
                col.child(form_field(
                    p,
                    loc.tr("服务端点 URL（如 http://127.0.0.1:8787/mcp）", "Endpoint URL (e.g. http://127.0.0.1:8787/mcp)"),
                    self.mcp_url_input.clone(),
                ))
                .child(form_field(
                    p,
                    loc.tr(
                        "认证或自定义请求头（可选，如 Authorization=Bearer ${env:WALDO_TOKEN}）",
                        "Headers (optional, e.g. Authorization=Bearer ${env:WALDO_TOKEN})",
                    ),
                    self.mcp_secret_kv_input.clone(),
                ))
            })
            .when_some(self.runtime.modal_error.clone(), |col, err| {
                col.child(
                    div()
                        .text_size(ui_length(12.0))
                        .text_color(p.danger.to_hsla())
                        .child(err),
                )
            })
            .child(
                div()
                    .w_full()
                    .pt(ui_length(4.0))
                    .flex()
                    .justify_end()
                    .gap(ui_length(8.0))
                    .child(button(
                        "mcp-modal-cancel",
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
                        "mcp-modal-save",
                        p,
                        if is_edit {
                            loc.tr("保存修改", "Save Changes")
                        } else {
                            loc.tr("添加服务", "Add Server")
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_mcp_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-mcp-editor",
            if is_edit {
                loc.tr("编辑 MCP 服务", "Edit MCP Server")
            } else {
                loc.tr("新增 MCP 服务", "Add MCP Server")
            },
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

    fn render_confirm_delete_skill(
        &self,
        p: &ThemePalette,
        skill_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let sid = skill_id.to_owned();
        let title = match loc {
            UiLocale::ZhCn => format!("移除技能 `{skill_id}`？"),
            UiLocale::EnUs => format!("Remove Skill `{skill_id}`?"),
        };
        alert_dialog_overlay(
            p,
            "alert-delete-skill",
            title,
            loc.tr(
                "将先从所有已启用的客户端 skills/ 目录中卸载该技能链接，并从 Preen 统一仓库中移除。",
                "Unmounts the skill from all enabled client skills/ directories and removes it from Preen's store.",
            ),
            loc.tr("取消", "Cancel"),
            loc.tr("确认移除", "Remove"),
            true,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
            cx.listener(move |this, _, window, cx| {
                this.confirm_remove_skill(&sid, window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_confirm_delete_mcp(
        &self,
        p: &ThemePalette,
        server_id: &str,
        progress: f32,
        interactive: bool,
        scrim_corners: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let loc = self.ui_prefs.locale;
        let mid = server_id.to_owned();
        let title = match loc {
            UiLocale::ZhCn => format!("移除 MCP 服务 `{server_id}`？"),
            UiLocale::EnUs => format!("Remove MCP Server `{server_id}`?"),
        };
        alert_dialog_overlay(
            p,
            "alert-delete-mcp",
            title,
            loc.tr(
                "将自动从所有已启用客户端的配置文件中无损移除该托管键，其他手写配置与注释保持不变。",
                "Removes only this managed key from enabled client configs while preserving all handwritten settings and comments.",
            ),
            loc.tr("取消", "Cancel"),
            loc.tr("确认移除", "Remove"),
            true,
            progress,
            interactive,
            scrim_corners,
            cx.listener(|this, _, window, cx| {
                this.close_modal(window, cx);
            }),
            cx.listener(move |this, _, window, cx| {
                this.confirm_remove_mcp(&mid, window, cx);
            }),
        )
        .into_any_element()
    }
}

fn form_field(p: &ThemePalette, label: &'static str, control: impl IntoElement) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(ui_length(5.0))
        .child(
            div()
                .text_size(ui_length(12.0))
                .text_color(p.muted.to_hsla())
                .child(label),
        )
        .child(control)
}
