//! All overlays for Preen: the unified `920x640px` Quaker-style Master-Detail Settings Workbench
//! (`settings_workbench_modal`), single-Agent batch toggle drawer, Skill import/create modal,
//! MCP server add/edit modal, and danger confirmation alert dialogs.

use gpui::{
    AnyElement, ClipboardItem, Context, Corners, FontWeight, PathPromptOptions, Pixels,
    SharedString, div, prelude::*, px,
};
use perch_ui::{
    IconName, ThemeDescriptor, ThemePalette,
    components::{
        ButtonSize, ButtonVariant, SettingsWorkbenchFooter, ToggleBadgeTone, alert_dialog_overlay,
        button, ergonomic_switch_tile, key_hint, modal_overlay, radio_option_card,
        segmented_pill_group, segmented_pill_item_sized, settings_kv_row, settings_nav_item,
        settings_page_header, settings_section_card, settings_workbench_modal, theme_swatch_card,
        toggle_option_card,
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
        state::{ActiveModal, SettingsCategory, SkillModalMode, ZOOM_RANGE},
        theme::{PreenTheme, ThemeFilter},
        views::{PreenAppView, mod_shortcut_prefix},
    },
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

        let nav_specs = [
            (SettingsCategory::Appearance, IconName::Layers, "外观与交互"),
            (SettingsCategory::MountAndBackup, IconName::Sliders, "挂载与备份"),
            (SettingsCategory::AgentPaths, IconName::Activity, "客户端与恢复"),
        ];
        let nav_items: Vec<AnyElement> = nav_specs
            .into_iter()
            .map(|(item_cat, icon, label)| {
                settings_nav_item(
                    p,
                    ("preen-settings-cat", item_cat.index()),
                    icon,
                    label,
                    cat == item_cat,
                    None,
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
            status_text: format!("{detected_cnt}/{} 客户端就绪", AgentId::ALL.len()).into(),
            summary_text: format!("{total_assets} 项资产").into(),
            version_text: format!("Preen v{}", env!("CARGO_PKG_VERSION")).into(),
        };

        let raw_pane = match cat {
            SettingsCategory::Appearance => self.render_settings_appearance_pane(p, cx),
            SettingsCategory::MountAndBackup => self.render_settings_mount_pane(p, cx),
            SettingsCategory::AgentPaths => self.render_settings_agent_paths_pane(p, cx),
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
            "软件设置",
            "管理紫晶工作台外观、界面缩放、技能软链挂载策略与客户端配置恢复",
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

        let filtered: Vec<PreenTheme> = PreenTheme::ALL
            .into_iter()
            .filter(|cand| filter.matches(*cand))
            .collect();

        let mut theme_grid = div().w_full().flex().flex_col().gap(ui_length(10.0));
        for pair in filtered.chunks(2) {
            let mut row = div().w_full().flex().gap(ui_length(10.0));
            for &cand in pair {
                let swatch_p = cand.palette();
                let default_badge = (cand == PreenTheme::PreenDark).then(|| "默认".into());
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
                "外观与交互",
                "管理界面主题、全局缩放、合成器背景高斯模糊、界面动效与键盘快捷键。",
                None,
            ))
            .child(
                settings_section_card(p, "界面主题")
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
                                    .child(
                                        "提供 10 套工作台主题，默认采用紫晶深色 / 凝脂紫晶浅色（Amethyst）配方，切换后立即生效。",
                                    ),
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
                                        "当前主题：{}（{}）",
                                        active_theme.name(),
                                        active_theme.subtitle()
                                    )),
                            )
                            .child(button(
                                "preen-reset-theme-btn",
                                p,
                                "恢复默认主题",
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
                settings_section_card(p, "缩放与窗口动效")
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
                                            .child("全局界面缩放"),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .child("基于 16px 动态基准调整界面字号与控件密度（85% – 125%）。"),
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
                        "窗口背景高斯模糊",
                        Some(if blur_supported {
                            ("毛玻璃合成".into(), ToggleBadgeTone::Success)
                        } else {
                            ("已安全回退实色".into(), ToggleBadgeTone::Amber)
                        }),
                        if blur_supported {
                            "启用系统合成器级背景毛玻璃与半透明明度层次。"
                        } else {
                            "当前桌面合成器未广播背景模糊能力，已自动回退为不透明实色以保障文字清晰度。"
                        },
                        None,
                        cx.listener(move |this, _, _, cx| {
                            let supported = refresh_compositor_window_blur_support();
                            if supported {
                                this.ui_prefs.window_blur = !this.ui_prefs.window_blur;
                                let _ = this.ui_prefs.save(&this.paths);
                            } else {
                                this.show_toast("当前桌面合成器未启用背景模糊，已保持实色回退", cx);
                            }
                            cx.notify();
                        }),
                    ))
                    .child(toggle_option_card(
                        p,
                        "preen-toggle-reduce-motion",
                        forced_motion || self.ui_prefs.reduce_motion,
                        "减弱界面动画",
                        forced_motion.then_some(("环境变量覆盖".into(), ToggleBadgeTone::Amber)),
                        "关闭环境呼吸脉冲与滑动过渡，界面状态切换瞬时完成。",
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
                settings_section_card(p, "键盘导航参考").child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .gap_x(ui_length(22.0))
                        .gap_y(ui_length(10.0))
                        .child(key_hint(p, format!("{mod_prefix},"), "打开或关闭软件设置"))
                        .child(key_hint(p, format!("{mod_prefix}1..3"), "切换总览 / Skills / MCP"))
                        .child(key_hint(p, format!("{mod_prefix}D"), "切换深浅色主题"))
                        .child(key_hint(p, "/", "聚焦当前视图搜索框"))
                        .child(key_hint(p, "Tab", "键盘焦点导航"))
                        .child(key_hint(p, "Esc", "关闭弹窗或清空搜索")),
                ),
            )
    }

    fn render_settings_mount_pane(&self, p: &ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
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
                segmented_pill_item_sized(
                    p,
                    ("preen-retention-pill", idx),
                    format!("保留 {count} 份"),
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
                "挂载与备份策略",
                "配置技能目录向各客户端挂载的文件系统方式，以及修改宿主配置前的滚动快照保留份数。",
                None,
            ))
            .child(
                settings_section_card(p, "技能目录挂载方式")
                    .child(radio_option_card(
                        p,
                        "mount-policy-symlink",
                        "符号链接优先（推荐）",
                        "在客户端 skills/ 下创建指向统一仓库的软链，编辑一次多端同步；Windows 无权限时自动回退复制。",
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
                        "原子目录复制",
                        "为目标客户端生成独立文件副本，适合跨文件系统或受限沙箱环境。",
                        policy == MountPolicy::CopyOnly,
                        cx.listener(|this, _, _, cx| {
                            this.config.settings.mount_policy = MountPolicy::CopyOnly;
                            let _ = this.config.save(&this.paths);
                            cx.notify();
                        }),
                    )),
            )
            .child(
                settings_section_card(p, "写前滚动备份")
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
                                            .child("单客户端保留快照上限"),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_length(11.8))
                                            .text_color(p.muted.to_hsla())
                                            .child("每次原位修改宿主配置前自动保存原文件快照，超出上限自动清理最早记录。"),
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
                        "备份存储根目录",
                        self.paths.shorten_home(&self.paths.backups_dir()),
                        true,
                        None,
                    ))
                    .child(settings_kv_row(
                        p,
                        "统一技能仓库目录",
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
        let mut container = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(20.0))
            .child(settings_page_header(
                p,
                "客户端路径与备份恢复",
                "检视本机各 AI 客户端的原生配置文件与技能目录路径，支持随时从最近一次写前快照一键恢复。",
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
                "复制",
                ButtonVariant::Outline,
                ButtonSize::Small,
                Some(IconName::Copy),
                false,
                false,
                None,
                cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(cfg_raw.clone()));
                    this.show_toast("已复制配置文件路径", cx);
                }),
            )
            .into_any_element();

            let copy_skills = button(
                SharedString::from(format!("copy-agent-skills-{}", agent.as_str())),
                p,
                "复制",
                ButtonVariant::Outline,
                ButtonSize::Small,
                Some(IconName::Copy),
                false,
                false,
                None,
                cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(skills_raw.clone()));
                    this.show_toast("已复制技能目录路径", cx);
                }),
            )
            .into_any_element();

            let backup_label = match &latest_bak {
                Some(info) => format!("最近快照：{}", info.timestamp_label),
                None => "暂无快照（尚未修改过该配置）".to_string(),
            };
            let has_bak = latest_bak.is_some();
            let restore_btn = button(
                SharedString::from(format!("restore-agent-bak-{}", agent.as_str())),
                p,
                "恢复最近备份",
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
                        "MCP 配置文件",
                        self.paths.shorten_home(&cfg_path),
                        true,
                        Some(copy_cfg),
                    ))
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(settings_kv_row(
                        p,
                        "Skills 挂载目录",
                        self.paths.shorten_home(&skills_dir),
                        true,
                        Some(copy_skills),
                    ))
                    .child(div().w_full().h(px(1.0)).bg(p.border_subtle))
                    .child(settings_kv_row(
                        p,
                        "配置快照状态",
                        backup_label,
                        false,
                        Some(restore_btn),
                    )),
            );
        }

        container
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
        let mut skill_tiles: Vec<AnyElement> = Vec::new();
        for (sid, entry) in &self.config.skills {
            let is_on = entry.agents.contains(&agent);
            let sid_click = sid.clone();
            let sub = entry
                .description
                .clone()
                .unwrap_or_else(|| "本地 SKILL.md 技能包".to_string());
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
                    .child(format!(
                        "针对 {}（{}）即时开关托管资产，切换后无需二次确认立即生效。",
                        agent.display_name(),
                        agent.subtitle()
                    )),
            )
            .child(
                div()
                    .text_size(ui_length(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text.to_hsla())
                    .child(format!("Skills（{}）", skill_tiles.len())),
            )
            .child(if skill_tiles.is_empty() {
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.subtle_text.to_hsla())
                    .child("暂无已纳管的 Skills")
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
                    .child(format!("MCP 服务（{}）", mcp_tiles.len())),
            )
            .child(if mcp_tiles.is_empty() {
                div()
                    .text_size(ui_length(12.0))
                    .text_color(p.subtle_text.to_hsla())
                    .child("暂无已纳管的 MCP 服务")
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

        modal_overlay(
            p,
            "modal-agent-batch",
            format!("{} · 配置启停", agent.display_name()),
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
        let mode = self.runtime.skill_modal_mode;
        let mode_idx = match mode {
            SkillModalMode::ImportLocal => 0,
            SkillModalMode::CreateNew => 1,
        };
        let mode_pills = vec![
            segmented_pill_item_sized(
                p,
                "skill-mode-import",
                "导入本地目录",
                Some(IconName::FolderOpen),
                mode == SkillModalMode::ImportLocal,
                None,
                true,
                11.0,
                5.5,
                12.5,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::ImportLocal;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
            segmented_pill_item_sized(
                p,
                "skill-mode-create",
                "新建技能模板",
                Some(IconName::Plus),
                mode == SkillModalMode::CreateNew,
                None,
                true,
                11.0,
                5.5,
                12.5,
                cx.listener(|this, _, _, cx| {
                    this.runtime.skill_modal_mode = SkillModalMode::CreateNew;
                    this.runtime.modal_error = None;
                    cx.notify();
                }),
            ),
        ];

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(ui_length(12.0))
            .child(segmented_pill_group(
                p,
                "skill-modal-mode-group",
                mode_idx,
                true,
                mode_pills,
            ))
            .when(mode == SkillModalMode::ImportLocal, |col| {
                col.child(form_field(
                    p,
                    "包含 SKILL.md 的本地目录路径",
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(ui_length(8.0))
                        .child(div().flex_1().min_w_0().child(self.skill_path_input.clone()))
                        .child(button(
                            "skill-browse-dir-btn",
                            p,
                            "浏览…",
                            ButtonVariant::Outline,
                            ButtonSize::Normal,
                            Some(IconName::Folder),
                            false,
                            false,
                            None,
                            cx.listener(|_, _, _, cx| {
                                let rx = cx.prompt_for_paths(PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some("选择包含 SKILL.md 的技能目录".into()),
                                });
                                cx.spawn(async move |view, cx| {
                                    if let Ok(Ok(Some(mut paths))) = rx.await
                                        && let Some(chosen) = paths.pop()
                                    {
                                        let _ = view.update(cx, |this, cx| {
                                            this.skill_path_input.update(cx, |inp, cx| {
                                                inp.set_text(&chosen.display().to_string(), cx);
                                            });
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
                    "自定义技能 ID（可选，留空自动从 SKILL.md 或目录名推导）",
                    self.skill_id_input.clone(),
                ))
            })
            .when(mode == SkillModalMode::CreateNew, |col| {
                col.child(form_field(
                    p,
                    "技能 ID（英文、数字与连字符，如 rust-gpui-craft）",
                    self.skill_id_input.clone(),
                ))
                .child(form_field(
                    p,
                    "一句话用途简介",
                    self.skill_desc_input.clone(),
                ))
            })
            .child(form_field(
                p,
                "标签（可选，使用逗号分隔，如 rust, gpui）",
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
                        "取消",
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
                        "skill-modal-submit",
                        p,
                        if mode == SkillModalMode::ImportLocal {
                            "导入入库"
                        } else {
                            "创建技能"
                        },
                        ButtonVariant::Primary,
                        ButtonSize::Normal,
                        None,
                        false,
                        false,
                        None,
                        cx.listener(|this, _, window, cx| {
                            this.submit_skill_modal(window, cx);
                        }),
                    )),
            );

        modal_overlay(
            p,
            "modal-skill-create-import",
            "添加本地 Skill",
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
                "服务标识名称（写入各客户端 mcpServers 的键名）",
                self.mcp_id_input.clone(),
            ))
            .child(form_field(
                p,
                "传输协议",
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
                    "启动命令（如 npx、uvx 或二进制路径）",
                    self.mcp_command_input.clone(),
                ))
                .child(form_field(
                    p,
                    "启动参数（以空格分隔，如 -y @modelcontextprotocol/server-filesystem /path）",
                    self.mcp_args_input.clone(),
                ))
                .child(form_field(
                    p,
                    "环境变量（可选，多对以分号分隔，如 KEY=VAL; API_TOKEN=${env:MY_TOKEN}）",
                    self.mcp_secret_kv_input.clone(),
                ))
            })
            .when(transport != McpTransport::Stdio, |col| {
                col.child(form_field(
                    p,
                    "服务端点 URL（如 http://127.0.0.1:8787/mcp）",
                    self.mcp_url_input.clone(),
                ))
                .child(form_field(
                    p,
                    "认证或自定义请求头（可选，如 Authorization=Bearer ${env:WALDO_TOKEN}）",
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
                        "取消",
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
                        if is_edit { "保存修改" } else { "添加服务" },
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
            if is_edit { "编辑 MCP 服务" } else { "新增 MCP 服务" },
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
        let sid = skill_id.to_owned();
        alert_dialog_overlay(
            p,
            "alert-delete-skill",
            format!("移除技能 `{skill_id}`？"),
            "将先从所有已启用的客户端 skills/ 目录中卸载该技能链接，并从 Preen 统一仓库中移除。",
            "取消",
            "确认移除",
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
        let mid = server_id.to_owned();
        alert_dialog_overlay(
            p,
            "alert-delete-mcp",
            format!("移除 MCP 服务 `{server_id}`？"),
            "将自动从所有已启用客户端的配置文件中无损移除该托管键，其他手写配置与注释保持不变。",
            "取消",
            "确认移除",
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
