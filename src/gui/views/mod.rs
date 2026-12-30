//! Root GPUI Workbench View for Preen: 6-view full-height sidebar + standalone Settings gear
//! (`Ctrl+,` / `⌘,`), `44px` unified topbar with Command Palette (`Ctrl+K` / `⌘K`) & release
//! update indicator, resident System Tray command bridge (`DesktopCommandHub` + `TraySnapshot`),
//! zero-UI-freeze background host drift watcher, cached Skill catalog (zero render-frame disk
//! I/O), full bilingual `UiLocale` live switching, smooth `PaletteCrossfade` + frosted backdrop,
//! ergonomic keyboard shortcuts, and semantic toned toasts.

mod agents;
pub mod command_palette;
mod mcp;
mod modals;
mod overview;
mod providers;
pub mod settings_modal;
mod skills;
pub mod sync_preview;
pub mod window_tray;
mod workflows;

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, AppContext, Context, Corners, Entity, FocusHandle, Focusable, FontWeight,
    ImageSource, KeyBinding, KeyDownEvent, MouseButton, Pixels, Resource, Subscription, Task,
    Window, actions, div, img, prelude::*, px,
};
use perch_ui::{
    Color, IconName, InputChanged, InputSubmitted, TextInput, ThemeDescriptor, ThemePalette,
    color::palette_color,
    components::{
        ButtonSize, ButtonVariant, NavBadgeTone, WindowChromeLabels, WindowChromeTone,
        apply_corners, button, button_with_spinner, inner_window_corner_radii, sidebar_footer_bar,
        sidebar_nav_item, sidebar_nav_track, topbar_badge_button, topbar_icon_button,
        topbar_search_trigger, unified_topbar, window_controls, window_corner_radii,
        window_resize_handles,
    },
    motion::{
        DURATION_FAST, DURATION_STANDARD, PageTransition, PaletteCrossfade, ambient_pulse_window,
        animated_bool, animated_presence_with_cx, ease_out_cubic, is_reduced,
        schedule_throttled_refresh, track_focus_visibility,
    },
    theme::BASE_REM_SIZE,
    ui_length,
};

use crate::{
    adapters::{adapter_for, compute_host_fingerprint_with_extra_dirs, parse_mcp_json_snippet},
    core::{
        agent_manager::{AgentPresence, ManagedAgentId, scan_agent_inventory},
        apply::{
            auto_configure_or_sync_all, consolidate_all_external_skills_to_store,
            consolidate_skill_to_standard_store, delete_managed_mcp, delete_managed_skill,
            execute_auto_configure, inspect_host_agents, install_or_update_builtin_preen_skill,
            plan_auto_configure, scan_host_agents, set_mcp_agents, set_mcp_agents_enabled,
            set_skill_agents_enabled, set_skill_targets, update_managed_git_skill,
            upsert_managed_mcp,
        },
        mcp_probe::probe_mcp_server,
        model::{AgentId, AutoConfigureOptions, McpServerEntry, McpTransport},
        provider_quota::{
            ModelConfig, ProviderConfig, ProvidersBundleToml, QuotaHealthLevel, QuotaLedger,
            QuotaWindowKind, RoleCandidateRule, RoutingRoleConfig, validate_model_id,
        },
        registry::{OwnershipLedger, PreenConfig},
        skill_catalog::build_skill_catalog,
        skill_store::{
            BUILTIN_PREEN_SKILL_ID, create_new_skill, import_git_skill, import_local_skill_dir,
            inspect_skill_detailed, update_skill_metadata,
        },
        skill_sync::{AdoptMode, adopt_external_skill},
        workflow::{
            WorkflowStage, WorkflowStageKind, delete_managed_workflow, export_workflow_toml_file,
            import_workflow_toml_file, new_blank_workflow_definition, save_workflow_definition,
            scan_workflows_store, set_workflow_agent_enabled, sync_global_routing_policy_skill,
        },
    },
    gui::{
        assets::APP_ICON_PATH,
        shell::{
            MACOS_TRAFFIC_LIGHT_CLEARANCE_X, SIDEBAR_WIDTH, WINDOW_CORNER_RADIUS,
            compositor_supports_window_blur, handle_csd_titlebar_mouse_down,
            macos_traffic_light_inset_active, platform_window_background,
            uses_custom_window_controls,
        },
        state::{
            ActiveModal, AgentBatchTab, AgentFilter, AgentInventoryFilter, CachedSkillCatalog,
            CommandPaletteState, KeyValueDraftRow, McpEditorMode, McpListFilter, PrimaryView,
            ProbeAllProgress, ProviderListFilter, RuntimeState, SettingsCategory, SkillListFilter,
            SkillModalMode, SkillSourceFilter, ToastTone, UiLocale, UiPreferences, WorkflowSubMode,
            ZOOM_RANGE,
        },
        theme::{PreenTheme, ThemeFilter},
        tray::{DesktopCommand, DesktopCommandHub, TrayController, TraySnapshot},
        views::window_tray::{AppWindowLaunchArgs, ClosePrompt, WindowResume},
    },
    platform::{BackupInfo, PreenPaths, validate_safe_slug},
    update::Updater,
};

actions!(
    preen_workbench,
    [
        SwitchOverview,
        SwitchSkills,
        SwitchMcp,
        SwitchAgents,
        SwitchProviders,
        SwitchWorkflows,
        ToggleCommandPalette,
        ToggleSettings,
        ToggleThemeMode,
        ToggleLocaleMode,
        RescanAll,
        OpenAutoConfigure,
        QuickAddAsset,
        QuitApp,
    ]
);

pub const fn mod_shortcut_prefix() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    }
}

fn secondary_key_binding<A: gpui::Action>(keystrokes: &str, action: A, cx: &App) -> KeyBinding {
    KeyBinding::load(keystrokes, Box::new(action), None, false, None, cx).unwrap()
}

pub fn bind_preen_keys(cx: &mut App, initial_theme: PreenTheme) {
    perch_ui::init(cx, initial_theme);
    let bindings = [
        secondary_key_binding("secondary-1", SwitchOverview, cx),
        secondary_key_binding("secondary-2", SwitchSkills, cx),
        secondary_key_binding("secondary-3", SwitchMcp, cx),
        secondary_key_binding("secondary-4", SwitchAgents, cx),
        secondary_key_binding("secondary-5", SwitchProviders, cx),
        secondary_key_binding("secondary-6", SwitchWorkflows, cx),
        secondary_key_binding("secondary-k", ToggleCommandPalette, cx),
        secondary_key_binding("secondary-,", ToggleSettings, cx),
        secondary_key_binding("secondary-d", ToggleThemeMode, cx),
        secondary_key_binding("secondary-l", ToggleLocaleMode, cx),
        secondary_key_binding("secondary-r", RescanAll, cx),
        secondary_key_binding("secondary-shift-s", OpenAutoConfigure, cx),
        secondary_key_binding("secondary-n", QuickAddAsset, cx),
        secondary_key_binding("secondary-q", QuitApp, cx),
    ];
    cx.bind_keys(bindings);
}

struct ActiveToast {
    message: String,
    tone: ToastTone,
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

    // Resident System Tray & Close-to-Tray lifecycle fields (contract with `window_tray.rs`)
    pub(super) hidden_window: Sender<WindowResume>,
    pub(super) tray_controller: TrayController,
    pub(super) command_hub: DesktopCommandHub,
    close_prompt: Option<ClosePrompt>,
    pub(super) last_close_prompt_unavailable: Cell<bool>,
    pub(super) command_listener_task: Option<Task<()>>,
    pub(super) drift_watch_task: Option<Task<()>>,
    pub(super) update_check_task: Option<Task<()>>,

    pub(super) root_focus: FocusHandle,
    pub(super) skill_search_input: Entity<TextInput>,
    pub(super) mcp_search_input: Entity<TextInput>,
    pub(super) agent_search_input: Entity<TextInput>,
    pub(super) provider_search_input: Entity<TextInput>,
    pub(super) workflow_search_input: Entity<TextInput>,
    pub(super) command_palette_input: Entity<TextInput>,
    pub(super) batch_search_input: Entity<TextInput>,

    // Skill create/import/edit/sources modal inputs
    pub(super) skill_path_input: Entity<TextInput>,
    pub(super) skill_git_url_input: Entity<TextInput>,
    pub(super) skill_git_subpath_input: Entity<TextInput>,
    pub(super) skill_id_input: Entity<TextInput>,
    pub(super) skill_desc_input: Entity<TextInput>,
    pub(super) skill_tags_input: Entity<TextInput>,
    pub(super) skill_source_path_input: Entity<TextInput>,

    // MCP create/edit modal inputs (Form + Structured KV + Paste JSON)
    pub(super) mcp_id_input: Entity<TextInput>,
    pub(super) mcp_command_input: Entity<TextInput>,
    pub(super) mcp_args_input: Entity<TextInput>,
    pub(super) mcp_url_input: Entity<TextInput>,
    pub(super) mcp_kv_key_input: Entity<TextInput>,
    pub(super) mcp_kv_val_input: Entity<TextInput>,
    pub(super) mcp_json_input: Entity<TextInput>,

    // Provider & Model create/edit modal inputs
    pub(super) provider_id_input: Entity<TextInput>,
    pub(super) provider_name_input: Entity<TextInput>,
    pub(super) provider_hours_input: Entity<TextInput>,
    pub(super) provider_probe_input: Entity<TextInput>,
    pub(super) provider_notes_input: Entity<TextInput>,
    pub(super) model_id_input: Entity<TextInput>,
    pub(super) model_name_input: Entity<TextInput>,
    pub(super) model_roles_input: Entity<TextInput>,
    pub(super) model_priority_input: Entity<TextInput>,

    // Workflow, Stage, and Routing Role inputs
    pub(super) workflow_id_input: Entity<TextInput>,
    pub(super) workflow_name_input: Entity<TextInput>,
    pub(super) workflow_desc_input: Entity<TextInput>,
    pub(super) workflow_tags_input: Entity<TextInput>,
    pub(super) stage_id_input: Entity<TextInput>,
    pub(super) stage_title_input: Entity<TextInput>,
    pub(super) stage_role_input: Entity<TextInput>,
    pub(super) stage_pinned_model_input: Entity<TextInput>,
    pub(super) stage_instruction_input: Entity<TextInput>,
    pub(super) stage_inputs_input: Entity<TextInput>,
    pub(super) stage_outputs_input: Entity<TextInput>,
    pub(super) stage_check_cmd_input: Entity<TextInput>,
    pub(super) stage_fail_goto_input: Entity<TextInput>,
    pub(super) stage_retries_input: Entity<TextInput>,
    pub(super) role_id_input: Entity<TextInput>,
    pub(super) role_desc_input: Entity<TextInput>,
    pub(super) role_intents_input: Entity<TextInput>,
    pub(super) cand_model_input: Entity<TextInput>,
    pub(super) cand_provider_input: Entity<TextInput>,
    pub(super) agent_args_input: Entity<TextInput>,

    theme_fade: PaletteCrossfade,
    theme_was_animating: bool,
    last_blur_active: Option<bool>,
    view_transition: PageTransition,
    pulse_origin: Instant,
    toast: Option<ActiveToast>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for PreenAppView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl PreenAppView {
    pub fn new(args: AppWindowLaunchArgs, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let paths = args.paths;
        let config = PreenConfig::load_or_default(&paths).unwrap_or_default();
        let ledger = OwnershipLedger::load_or_default(&paths).unwrap_or_default();
        let ui_prefs = UiPreferences::load_or_default(&paths);
        let scan_report = inspect_host_agents(&paths, &config, &ledger);
        let agent_inventory = crate::core::agent_manager::scan_agent_presence_fast(&paths);
        let selected_managed_agent = agent_inventory
            .items
            .iter()
            .find(|i| i.presence != AgentPresence::NotInstalled)
            .map(|i| i.id)
            .or_else(|| ManagedAgentId::ALL.first().copied());
        let agent_latest_backups = collect_agent_latest_backups(&paths);
        let skill_catalog_snapshot =
            build_skill_catalog(&paths, &config.skills, &config.skill_sources);
        let mut skill_catalog = CachedSkillCatalog::default();
        skill_catalog.rebuild_managed(&paths, &config.skills, &config.skill_sources);
        let extra_dirs = config.enabled_skill_source_paths(&paths);
        let host_fingerprint = compute_host_fingerprint_with_extra_dirs(&paths, &extra_dirs);

        let selected_skill = config.skills.keys().next().cloned();
        let selected_external_skill = if selected_skill.is_none() {
            skill_catalog_snapshot
                .skills
                .iter()
                .find(|s| !s.is_managed)
                .map(|s| s.id.clone())
        } else {
            None
        };
        let selected_mcp = config.mcp_servers.keys().next().cloned();
        let quota_ledger = QuotaLedger::load_or_default(&paths).unwrap_or_default();
        let workflows_catalog = scan_workflows_store(&paths);
        let selected_provider = config.providers.keys().next().cloned();
        let selected_workflow = workflows_catalog.first().map(|w| w.id.clone());
        let selected_role = config.routing.roles.keys().next().cloned();
        let loc = ui_prefs.locale;

        let skill_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "搜索技能名称、简介或标签 (/)",
                    "Search skills, summaries, or tags (/)",
                ),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });
        let mcp_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "搜索 MCP 服务或端点 (/)",
                    "Search MCP servers or endpoints (/)",
                ),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });
        let agent_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "搜索 Agent 名称或命令 (/)",
                    "Search agent name or command (/)",
                ),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });
        let provider_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "搜索供应商或模型名称 (/)",
                    "Search provider or model name (/)",
                ),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });
        let workflow_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "搜索工作流或路由角色 (/)",
                    "Search workflows or routing roles (/)",
                ),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });
        let command_palette_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "输入命令、视图、Skill 或 MCP 名称…",
                    "Type a command, view, Skill, or MCP server…",
                ),
            )
            .with_leading_icon(IconName::Search)
            .with_clearable(true)
        });
        let batch_search_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "筛选此客户端的 Skills 或 MCP…",
                    "Filter Skills or MCPs for this client…",
                ),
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
                loc.tr(
                    "简述该技能解决的核心任务与触发场景",
                    "Concise summary of what this skill does",
                ),
            )
        });
        let skill_tags_input = cx.new(|cx| TextInput::new(cx, "", "rust, gpui"));
        let skill_source_path_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "输入或浏览本地技能目录路径（如 ~/my-skills）",
                    "Enter or browse a local skill folder (e.g. ~/my-skills)",
                ),
            )
        });

        let mcp_id_input = cx.new(|cx| TextInput::new(cx, "", "context7 / postgres-local"));
        let mcp_command_input = cx.new(|cx| TextInput::monospace(cx, "", "npx"));
        let mcp_args_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                "-y @modelcontextprotocol/server-postgres postgresql://localhost/dev",
            )
        });
        let mcp_url_input =
            cx.new(|cx| TextInput::monospace(cx, "", "https://mcp.example.com/mcp"));
        let mcp_kv_key_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                loc.tr("键名（如 API_TOKEN）", "Key (e.g. API_TOKEN)"),
            )
        });
        let mcp_kv_val_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                loc.tr(
                    "值（如 ${env:MY_API_TOKEN}）",
                    "Value (e.g. ${env:MY_API_TOKEN})",
                ),
            )
        });
        let mcp_json_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                r#"{"mcpServers":{"context7":{"command":"npx","args":["-y","@upstash/context7-mcp"]}}}"#,
            )
        });

        let provider_id_input = cx.new(|cx| TextInput::monospace(cx, "", "my-provider"));
        let provider_name_input =
            cx.new(|cx| TextInput::new(cx, "", loc.tr("供应商显示名称", "Provider display name")));
        let provider_hours_input = cx.new(|cx| TextInput::monospace(cx, "5", "5"));
        let provider_probe_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                loc.tr(
                    "可选探针命令（输出 {\"remaining_pct\": 80}）",
                    "Optional probe command (prints {\"remaining_pct\": 80})",
                ),
            )
        });
        let provider_notes_input =
            cx.new(|cx| TextInput::new(cx, "", loc.tr("可选备注说明", "Optional notes")));
        let model_id_input = cx.new(|cx| TextInput::monospace(cx, "", "vendor/model-name"));
        let model_name_input =
            cx.new(|cx| TextInput::new(cx, "", loc.tr("可选友好展示名", "Optional display name")));
        let model_roles_input = cx.new(|cx| TextInput::monospace(cx, "", "fast, code, review"));
        let model_priority_input = cx.new(|cx| TextInput::monospace(cx, "80", "80"));

        let workflow_id_input = cx.new(|cx| TextInput::monospace(cx, "", "my-delivery-flow"));
        let workflow_name_input =
            cx.new(|cx| TextInput::new(cx, "", loc.tr("工作流名称", "Workflow display name")));
        let workflow_desc_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "简述该工作流的适用场景与阶段目标",
                    "Brief description of this workflow",
                ),
            )
        });
        let workflow_tags_input = cx.new(|cx| TextInput::new(cx, "", "delivery, review"));

        let stage_id_input = cx.new(|cx| TextInput::monospace(cx, "", "step-1"));
        let stage_title_input =
            cx.new(|cx| TextInput::new(cx, "", loc.tr("阶段标题", "Stage title")));
        let stage_role_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                loc.tr(
                    "路由角色（如 code，留空走宿主交互）",
                    "Role ID (e.g. code, blank for host chat)",
                ),
            )
        });
        let stage_pinned_model_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                loc.tr("可选固定模型 ID", "Optional pinned model ID"),
            )
        });
        let stage_instruction_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "阶段执行指令（支持 {{task}} 与 {{slug}} 变量）",
                    "Stage instruction (supports {{task}} and {{slug}})",
                ),
            )
        });
        let stage_inputs_input =
            cx.new(|cx| TextInput::monospace(cx, "", ".preen/flow/{{slug}}/01-spec.md"));
        let stage_outputs_input =
            cx.new(|cx| TextInput::monospace(cx, "", ".preen/flow/{{slug}}/02-result.md"));
        let stage_check_cmd_input = cx.new(|cx| TextInput::monospace(cx, "", "cargo test"));
        let stage_fail_goto_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "",
                loc.tr(
                    "失败回跳阶段 ID（可选）",
                    "Rollback stage ID on failure (optional)",
                ),
            )
        });
        let stage_retries_input = cx.new(|cx| TextInput::monospace(cx, "3", "3"));

        let role_id_input = cx.new(|cx| TextInput::monospace(cx, "", "code"));
        let role_desc_input = cx.new(|cx| {
            TextInput::new(
                cx,
                "",
                loc.tr(
                    "角色职责说明（如主力编码实现）",
                    "Role responsibility summary",
                ),
            )
        });
        let role_intents_input = cx.new(|cx| TextInput::new(cx, "", "implement, refactor, bugfix"));
        let cand_model_input = cx
            .new(|cx| TextInput::monospace(cx, "", loc.tr("可选指定模型 ID", "Optional model ID")));
        let cand_provider_input = cx.new(|cx| {
            TextInput::monospace(cx, "", loc.tr("可选所属供应商 ID", "Optional provider ID"))
        });
        let agent_args_input = cx.new(|cx| {
            TextInput::monospace(
                cx,
                "[]",
                loc.tr(
                    "[\"--auto\"]（JSON 字符串数组）",
                    "[\"--auto\"] (JSON string array)",
                ),
            )
        });

        let root_focus = cx.focus_handle();
        window.focus(&root_focus, cx);
        window.set_rem_size(px(BASE_REM_SIZE * ui_prefs.zoom_factor()));

        // Register OS window close handler (`×`, Alt+F4, `Cmd+W`)
        Self::register_close_handler(window, cx);

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe_window_bounds(window, |this, win, _cx| {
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
        }));

        // Command palette input change & Enter submit
        subscriptions.push(cx.subscribe(
            &command_palette_input,
            |this, _, _: &InputChanged, cx| {
                this.runtime.command_palette.reset();
                cx.notify();
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &command_palette_input,
            window,
            |this, _, _: &InputSubmitted, window, cx| {
                if this.active_modal == Some(ActiveModal::CommandPalette) {
                    this.execute_selected_palette_entry(window, cx);
                }
            },
        ));

        // Structured KV inputs: Enter commits row immediately
        for kv_inp in [&mcp_kv_key_input, &mcp_kv_val_input] {
            subscriptions.push(cx.subscribe(kv_inp, |this, _, _: &InputSubmitted, cx| {
                if matches!(this.active_modal, Some(ActiveModal::McpEditor { .. })) {
                    this.commit_mcp_kv_row(cx);
                }
            }));
        }

        // Skill source path input: Enter adds custom skill directory
        subscriptions.push(cx.subscribe(
            &skill_source_path_input,
            |this, _, _: &InputSubmitted, cx| {
                if matches!(
                    this.active_modal,
                    Some(ActiveModal::SkillSources | ActiveModal::Settings)
                ) {
                    this.submit_add_custom_skill_source(cx);
                }
            },
        ));

        // Skill modal inputs: Enter submits active Skill modal
        for inp in [
            &skill_path_input,
            &skill_git_url_input,
            &skill_git_subpath_input,
            &skill_id_input,
            &skill_desc_input,
            &skill_tags_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| match this.active_modal.clone() {
                    Some(ActiveModal::SkillCreateOrImport) => this.submit_skill_modal(window, cx),
                    Some(ActiveModal::SkillEditMeta { skill_id }) => {
                        this.submit_skill_edit_meta(&skill_id, window, cx);
                    }
                    _ => {}
                },
            ));
        }

        // MCP form inputs: Enter submits MCP modal
        for inp in [
            &mcp_id_input,
            &mcp_command_input,
            &mcp_args_input,
            &mcp_url_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| {
                    if matches!(this.active_modal, Some(ActiveModal::McpEditor { .. })) {
                        this.submit_mcp_modal(window, cx);
                    }
                },
            ));
        }

        // Provider & Model modal Enter submit
        for inp in [
            &provider_id_input,
            &provider_name_input,
            &provider_hours_input,
            &provider_probe_input,
            &provider_notes_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| {
                    if matches!(this.active_modal, Some(ActiveModal::ProviderEditor { .. })) {
                        this.submit_provider_modal(window, cx);
                    }
                },
            ));
        }
        for inp in [
            &model_id_input,
            &model_name_input,
            &model_roles_input,
            &model_priority_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| {
                    if matches!(this.active_modal, Some(ActiveModal::ModelEditor { .. })) {
                        this.submit_model_modal(window, cx);
                    }
                },
            ));
        }

        // Workflow, Stage, Role, and Candidate inputs Enter submit
        for inp in [
            &workflow_id_input,
            &workflow_name_input,
            &workflow_desc_input,
            &workflow_tags_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| {
                    if matches!(this.active_modal, Some(ActiveModal::WorkflowEditor { .. })) {
                        this.submit_workflow_modal(window, cx);
                    }
                },
            ));
        }
        for inp in [
            &stage_id_input,
            &stage_title_input,
            &stage_role_input,
            &stage_pinned_model_input,
            &stage_instruction_input,
            &stage_inputs_input,
            &stage_outputs_input,
            &stage_check_cmd_input,
            &stage_fail_goto_input,
            &stage_retries_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| {
                    if matches!(
                        this.active_modal,
                        Some(ActiveModal::WorkflowStageEditor { .. })
                    ) {
                        this.submit_workflow_stage_modal(window, cx);
                    }
                },
            ));
        }
        for inp in [&role_id_input, &role_desc_input, &role_intents_input] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| {
                    if matches!(
                        this.active_modal,
                        Some(ActiveModal::RoutingRoleEditor { .. })
                    ) {
                        this.submit_routing_role_modal(window, cx);
                    }
                },
            ));
        }
        for inp in [&cand_model_input, &cand_provider_input] {
            subscriptions.push(cx.subscribe_in(
                inp,
                window,
                |this, _, _: &InputSubmitted, window, cx| {
                    if matches!(
                        this.active_modal,
                        Some(ActiveModal::RoleCandidateEditor { .. })
                    ) {
                        this.submit_role_candidate_modal(window, cx);
                    }
                },
            ));
        }
        subscriptions.push(cx.subscribe_in(
            &agent_args_input,
            window,
            |this, _, _: &InputSubmitted, window, cx| {
                if matches!(this.active_modal, Some(ActiveModal::AgentArgsEditor { .. })) {
                    this.submit_agent_args_modal(window, cx);
                }
            },
        ));

        let updater = Updater::default();
        let initial_palette = ui_prefs.theme.palette();

        // Background Task 1: Silent startup release check + full background agent storage size scan
        let updater_bg = updater.clone();
        let startup_inv_paths = paths.clone();
        let update_check_task = Some(cx.spawn(async move |view, cx| {
            let full_inv = cx
                .background_executor()
                .spawn(async move { scan_agent_inventory(&startup_inv_paths, false) })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.agent_inventory = full_inv;
                cx.notify();
            });
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = cx
                .background_executor()
                .spawn(async move { updater_bg.check_auto() })
                .await;
            let _ = view.update(cx, |this, cx| {
                this.push_tray_snapshot();
                cx.notify();
            });
        }));

        // Background Task 2: Zero-parsing host mtime drift watcher (runs full rescan off UI thread)
        let watch_paths = paths.clone();
        let drift_watch_task = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(4)).await;
                let extra_opt = view
                    .update(cx, |this, _| {
                        if this.runtime.submitting_git_import
                            || this.runtime.pulling_git_skill.is_some()
                            || this.runtime.syncing_background
                        {
                            None
                        } else {
                            Some((
                                this.config.enabled_skill_source_paths(&this.paths),
                                this.runtime.host_fingerprint,
                            ))
                        }
                    })
                    .ok();
                let Some(maybe_check) = extra_opt else {
                    break;
                };
                let Some((extra_dirs, known_fp)) = maybe_check else {
                    continue;
                };
                let wp = watch_paths.clone();
                let refreshed = cx
                    .background_executor()
                    .spawn(async move {
                        let fp = compute_host_fingerprint_with_extra_dirs(&wp, &extra_dirs);
                        if fp == known_fp {
                            return None;
                        }
                        let fresh_cfg = PreenConfig::load_or_default(&wp).ok()?;
                        let fresh_ledger = OwnershipLedger::load_or_default(&wp).ok()?;
                        let report = inspect_host_agents(&wp, &fresh_cfg, &fresh_ledger);
                        let backups = collect_agent_latest_backups(&wp);
                        let catalog =
                            build_skill_catalog(&wp, &fresh_cfg.skills, &fresh_cfg.skill_sources);
                        let fresh_quota = QuotaLedger::load_or_default(&wp).unwrap_or_default();
                        let fresh_wfs = scan_workflows_store(&wp);
                        let fresh_inv = scan_agent_inventory(&wp, false);
                        Some((
                            fp,
                            fresh_cfg,
                            fresh_ledger,
                            report,
                            backups,
                            catalog,
                            fresh_quota,
                            fresh_wfs,
                            fresh_inv,
                        ))
                    })
                    .await;

                if let Some((
                    fp,
                    fresh_cfg,
                    fresh_ledger,
                    report,
                    backups,
                    catalog,
                    fresh_quota,
                    fresh_wfs,
                    fresh_inv,
                )) = refreshed
                {
                    let keep = view.update(cx, |this, cx| {
                        this.runtime.host_fingerprint = fp;
                        this.config = fresh_cfg;
                        this.ledger = fresh_ledger;
                        this.runtime.scan_report = report;
                        this.runtime.agent_latest_backups = backups;
                        this.runtime.skill_catalog_snapshot = catalog;
                        this.runtime.quota_ledger = fresh_quota;
                        this.runtime.workflows_catalog = fresh_wfs;
                        this.runtime.agent_inventory = fresh_inv;
                        this.runtime.skill_catalog.rebuild_managed(
                            &this.paths,
                            &this.config.skills,
                            &this.config.skill_sources,
                        );
                        this.push_tray_snapshot();
                        cx.notify();
                    });
                    if keep.is_err() {
                        break;
                    }
                }
            }
        }));

        // Background Task 3: Zero-wakeup Condvar DesktopCommandHub listener (tray + single-instance)
        args.command_hub.reset_window_closed();
        let hub_bg = args.command_hub.clone();
        let command_listener_task = Some(cx.spawn_in(window, async move |view, cx| {
            loop {
                let hub_wait = hub_bg.clone();
                let next_cmd = cx
                    .background_executor()
                    .spawn(async move { hub_wait.wait_while_window_open() })
                    .await;
                let Some(cmd) = next_cmd else {
                    break;
                };
                let res = cx.update(|window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.handle_desktop_command(cmd, window, cx);
                    });
                });
                if res.is_err() {
                    break;
                }
            }
        }));

        let mut view = Self {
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
                agent_inventory,
                selected_managed_agent,
                agent_inventory_filter: AgentInventoryFilter::All,
                agent_show_uninstalled: false,
                agents_scanning: false,
                busy_agent_action: None,
                agent_clean_include_sessions: false,
                agent_uninstall_purge_data: false,
                agent_action_outcomes: BTreeMap::new(),
                agent_latest_backups,
                host_fingerprint,
                skill_catalog,
                skill_catalog_snapshot,
                selected_skill,
                selected_external_skill,
                selected_mcp,
                skill_filter: SkillListFilter::All,
                skill_source_filter: SkillSourceFilter::All,
                skill_agent_filter: AgentFilter::All,
                mcp_filter: McpListFilter::All,
                mcp_agent_filter: AgentFilter::All,
                reveal_mcp_secrets: false,
                mcp_expand_tools: false,
                probing_mcp: None,
                probing_all_mcps: None,
                probe_reports: BTreeMap::new(),
                pulling_git_skill: None,
                submitting_git_import: false,
                syncing_background: false,
                settings_category: SettingsCategory::Appearance,
                theme_filter: ThemeFilter::All,
                skill_modal_mode: SkillModalMode::ImportLocal,
                skill_source_recursive: false,
                mcp_modal_transport: McpTransport::Stdio,
                mcp_editor_mode: McpEditorMode::Form,
                mcp_kv_rows: Vec::new(),
                mcp_kv_editing_index: None,
                mcp_enable_all_detected: true,
                mcp_draft_probing: false,
                mcp_draft_probe: None,
                show_undetected_agents: false,
                expand_skill_summary: false,
                expand_skill_md: false,
                auto_config_options: AutoConfigureOptions::quick_sync(),
                auto_config_plan: None,
                sync_preview: None,
                command_palette: CommandPaletteState::default(),
                agent_batch_tab: AgentBatchTab::Skills,
                agent_batch_status_filter: SkillListFilter::All,
                modal_error: None,
                quota_ledger,
                provider_filter: ProviderListFilter::All,
                selected_provider,
                probing_provider: None,
                provider_draft_window: QuotaWindowKind::Rolling,
                provider_draft_agents: BTreeSet::new(),
                model_draft_agents: BTreeSet::new(),
                workflows_catalog,
                workflow_sub_mode: WorkflowSubMode::Pipelines,
                selected_workflow,
                selected_role,
                selected_stage_index: 0,
                show_workflow_toml_source: false,
                expanded_workflow_checks: BTreeSet::new(),
                stage_draft_kind: WorkflowStageKind::Task,
                stage_draft_pinned_agent: None,
                stage_draft_worktree: false,
                candidate_draft_agent: ManagedAgentId::Codex,
            },
            hidden_window: args.hidden_window,
            tray_controller: args.tray_controller,
            command_hub: args.command_hub,
            close_prompt: None,
            last_close_prompt_unavailable: Cell::new(false),
            command_listener_task,
            drift_watch_task,
            update_check_task,
            root_focus,
            skill_search_input,
            mcp_search_input,
            agent_search_input,
            provider_search_input,
            workflow_search_input,
            command_palette_input,
            batch_search_input,
            skill_path_input,
            skill_git_url_input,
            skill_git_subpath_input,
            skill_id_input,
            skill_desc_input,
            skill_tags_input,
            skill_source_path_input,
            mcp_id_input,
            mcp_command_input,
            mcp_args_input,
            mcp_url_input,
            mcp_kv_key_input,
            mcp_kv_val_input,
            mcp_json_input,
            provider_id_input,
            provider_name_input,
            provider_hours_input,
            provider_probe_input,
            provider_notes_input,
            model_id_input,
            model_name_input,
            model_roles_input,
            model_priority_input,
            workflow_id_input,
            workflow_name_input,
            workflow_desc_input,
            workflow_tags_input,
            stage_id_input,
            stage_title_input,
            stage_role_input,
            stage_pinned_model_input,
            stage_instruction_input,
            stage_inputs_input,
            stage_outputs_input,
            stage_check_cmd_input,
            stage_fail_goto_input,
            stage_retries_input,
            role_id_input,
            role_desc_input,
            role_intents_input,
            cand_model_input,
            cand_provider_input,
            agent_args_input,
            theme_fade: PaletteCrossfade::new(initial_palette),
            theme_was_animating: false,
            last_blur_active: None,
            view_transition: PageTransition::new(0, DURATION_STANDARD, 8.0),
            pulse_origin: Instant::now(),
            toast: None,
            _subscriptions: subscriptions,
        };

        if let Some(resume) = args.resume
            && let Some((msg, tone)) = view.restore_from_resume(resume)
        {
            view.toast = Some(ActiveToast {
                message: msg,
                tone,
                shown_at: Instant::now(),
            });
        }
        view.tray_controller.set_window_visible(true);
        view.push_tray_snapshot();
        view.rescan_agent_inventory_async(false, cx);
        view
    }

    pub(super) fn detected_agent_set(&self) -> BTreeSet<AgentId> {
        self.runtime.scan_report.detected_agent_set()
    }

    pub(super) fn push_tray_snapshot(&self) {
        let detected_agents = self
            .runtime
            .scan_report
            .agents
            .iter()
            .filter(|a| a.detected)
            .count();
        let update_available = self.updater.snapshot().target_version;
        self.tray_controller.update_snapshot(TraySnapshot {
            locale: self.ui_prefs.locale,
            window_visible: true,
            detected_agents,
            total_agents: AgentId::ALL.len(),
            managed_skills: self.config.skills.len(),
            managed_mcps: self.config.mcp_servers.len(),
            pending_attention: self.runtime.scan_report.pending_attention_count(),
            update_available,
        });
    }

    fn handle_desktop_command(
        &mut self,
        cmd: DesktopCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            DesktopCommand::ShowOrFocus => {
                cx.activate(true);
                window.activate_window();
            }
            DesktopCommand::HideToTray => {
                self.hide_to_tray_directly(window, cx);
            }
            DesktopCommand::OpenView(target) => {
                self.active_modal = None;
                self.active_view = target.into();
                cx.activate(true);
                window.activate_window();
                cx.notify();
            }
            DesktopCommand::OpenSettings => {
                self.active_modal = Some(ActiveModal::Settings);
                cx.activate(true);
                window.activate_window();
                cx.notify();
            }
            DesktopCommand::QuickAutoSync => {
                self.trigger_quick_auto_sync(cx);
            }
            DesktopCommand::RescanHost => {
                self.refresh_host_scan_async(true, cx);
            }
            DesktopCommand::Quit => {
                self.quit_desktop(window, cx);
            }
        }
    }

    pub(super) fn rebuild_local_caches(&mut self) {
        self.runtime.scan_report = inspect_host_agents(&self.paths, &self.config, &self.ledger);
        let mut fresh_inv = scan_agent_inventory(&self.paths, false);
        agents::carry_forward_probed_versions(&self.runtime.agent_inventory, &mut fresh_inv);
        self.runtime.agent_inventory = fresh_inv;
        self.runtime.agent_latest_backups = collect_agent_latest_backups(&self.paths);
        self.runtime.skill_catalog_snapshot =
            build_skill_catalog(&self.paths, &self.config.skills, &self.config.skill_sources);
        self.runtime.skill_catalog.rebuild_managed(
            &self.paths,
            &self.config.skills,
            &self.config.skill_sources,
        );
        self.runtime.quota_ledger = QuotaLedger::load_or_default(&self.paths).unwrap_or_default();
        self.runtime.workflows_catalog = scan_workflows_store(&self.paths);
        let extra = self.config.enabled_skill_source_paths(&self.paths);
        self.runtime.host_fingerprint =
            compute_host_fingerprint_with_extra_dirs(&self.paths, &extra);
        self.push_tray_snapshot();
    }

    pub(super) fn show_toast_toned(
        &mut self,
        msg: impl Into<String>,
        tone: ToastTone,
        cx: &mut Context<Self>,
    ) {
        self.toast = Some(ActiveToast {
            message: msg.into(),
            tone,
            shown_at: Instant::now(),
        });
        cx.notify();
    }

    fn current_toast(&mut self) -> Option<(String, ToastTone, f32, bool)> {
        let t = self.toast.as_ref()?;
        let elapsed = t.shown_at.elapsed().as_secs_f32();
        if elapsed >= 2.85 {
            self.toast = None;
            return None;
        }
        if elapsed < 0.16 {
            Some((
                t.message.clone(),
                t.tone,
                (elapsed / 0.16).clamp(0.0, 1.0),
                true,
            ))
        } else if elapsed < 2.55 {
            Some((t.message.clone(), t.tone, 1.0, false))
        } else {
            let rem = (2.85 - elapsed) / 0.30;
            Some((t.message.clone(), t.tone, rem.clamp(0.0, 1.0), true))
        }
    }

    pub(super) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_modal = None;
        self.runtime.modal_error = None;
        self.runtime.mcp_kv_editing_index = None;
        self.runtime.mcp_draft_probe = None;
        window.focus(&self.root_focus, cx);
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
        next.set_global();
        let _ = self.ui_prefs.save(&self.paths);

        // Live-refresh every localized TextInput placeholder immediately
        self.skill_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "搜索技能名称、简介或标签 (/)",
                    "Search skills, summaries, or tags (/)",
                ),
                cx,
            );
        });
        self.mcp_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "搜索 MCP 服务或端点 (/)",
                    "Search MCP servers or endpoints (/)",
                ),
                cx,
            );
        });
        self.agent_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "搜索 Agent 名称或命令 (/)",
                    "Search agent name or command (/)",
                ),
                cx,
            );
        });
        self.provider_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "搜索供应商或模型名称 (/)",
                    "Search provider or model name (/)",
                ),
                cx,
            );
        });
        self.workflow_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "搜索工作流或路由角色 (/)",
                    "Search workflows or routing roles (/)",
                ),
                cx,
            );
        });
        self.command_palette_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "输入命令、视图、Skill 或 MCP 名称…",
                    "Type a command, view, Skill, or MCP server…",
                ),
                cx,
            );
        });
        self.batch_search_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "筛选此客户端的 Skills 或 MCP…",
                    "Filter Skills or MCPs for this client…",
                ),
                cx,
            );
        });
        self.skill_desc_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "简述该技能解决的核心任务与触发场景",
                    "Concise summary of what this skill does",
                ),
                cx,
            );
        });
        self.skill_source_path_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "输入或浏览本地技能目录路径（如 ~/my-skills）",
                    "Enter or browse a local skill folder (e.g. ~/my-skills)",
                ),
                cx,
            );
        });
        self.mcp_kv_key_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("键名（如 API_TOKEN）", "Key (e.g. API_TOKEN)"), cx);
        });
        self.mcp_kv_val_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "值（如 ${env:MY_API_TOKEN}）",
                    "Value (e.g. ${env:MY_API_TOKEN})",
                ),
                cx,
            );
        });
        self.provider_name_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("供应商显示名称", "Provider display name"), cx);
        });
        self.provider_probe_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "可选探针命令（输出 {\"remaining_pct\": 80}）",
                    "Optional probe command (prints {\"remaining_pct\": 80})",
                ),
                cx,
            );
        });
        self.provider_notes_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("可选备注说明", "Optional notes"), cx);
        });
        self.model_name_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("可选友好展示名", "Optional display name"), cx);
        });
        self.workflow_name_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("工作流名称", "Workflow display name"), cx);
        });
        self.workflow_desc_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "简述该工作流的适用场景与阶段目标",
                    "Brief description of this workflow",
                ),
                cx,
            );
        });
        self.stage_title_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("阶段标题", "Stage title"), cx);
        });
        self.stage_role_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "路由角色（如 code，留空走宿主交互）",
                    "Role ID (e.g. code, blank for host chat)",
                ),
                cx,
            );
        });
        self.stage_pinned_model_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("可选固定模型 ID", "Optional pinned model ID"), cx);
        });
        self.stage_instruction_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "阶段执行指令（支持 {{task}} 与 {{slug}} 变量）",
                    "Stage instruction (supports {{task}} and {{slug}})",
                ),
                cx,
            );
        });
        self.stage_fail_goto_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "失败回跳阶段 ID（可选）",
                    "Rollback stage ID on failure (optional)",
                ),
                cx,
            );
        });
        self.role_desc_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "角色职责说明（如主力编码实现）",
                    "Role responsibility summary",
                ),
                cx,
            );
        });
        self.cand_model_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("可选指定模型 ID", "Optional model ID"), cx);
        });
        self.cand_provider_input.update(cx, |i, cx| {
            i.set_placeholder(next.tr("可选所属供应商 ID", "Optional provider ID"), cx);
        });
        self.agent_args_input.update(cx, |i, cx| {
            i.set_placeholder(
                next.tr(
                    "[\"--auto\"]（JSON 字符串数组）",
                    "[\"--auto\"] (JSON string array)",
                ),
                cx,
            );
        });

        self.push_tray_snapshot();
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
        let loc = self.ui_prefs.locale;
        if let Err(err) = open::that(path) {
            self.show_toast_toned(
                format!("{}: {err}", loc.tr("打开目录失败", "Failed to open folder")),
                ToastTone::Error,
                cx,
            );
        }
    }

    pub(super) fn open_url_in_browser(&mut self, url: &str, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        if let Err(err) = open::that(url) {
            self.show_toast_toned(
                format!("{}: {err}", loc.tr("打开链接失败", "Failed to open URL")),
                ToastTone::Error,
                cx,
            );
        }
    }

    pub(super) fn refresh_host_scan_async(&mut self, show_notice: bool, cx: &mut Context<Self>) {
        if self.runtime.syncing_background {
            return;
        }
        self.runtime.syncing_background = true;
        cx.notify();

        let paths_bg = self.paths.clone();
        let config_bg = self.config.clone();
        let ledger_bg = self.ledger.clone();
        let task = cx.background_executor().spawn(async move {
            let report = inspect_host_agents(&paths_bg, &config_bg, &ledger_bg);
            let agent_inv = scan_agent_inventory(&paths_bg, true);
            let backups = collect_agent_latest_backups(&paths_bg);
            let catalog =
                build_skill_catalog(&paths_bg, &config_bg.skills, &config_bg.skill_sources);
            let extra = config_bg.enabled_skill_source_paths(&paths_bg);
            let fp = compute_host_fingerprint_with_extra_dirs(&paths_bg, &extra);
            (report, agent_inv, backups, catalog, fp)
        });

        cx.spawn(async move |view, cx| {
            let (report, agent_inv, backups, catalog, fp) = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.syncing_background = false;
                let pending = report.pending_attention_count();
                this.runtime.scan_report = report;
                this.runtime.agent_inventory = agent_inv;
                this.runtime.agent_latest_backups = backups;
                this.runtime.skill_catalog_snapshot = catalog;
                this.runtime.skill_catalog.rebuild_managed(
                    &this.paths,
                    &this.config.skills,
                    &this.config.skill_sources,
                );
                this.runtime.host_fingerprint = fp;
                this.push_tray_snapshot();

                if show_notice {
                    let loc = this.ui_prefs.locale;
                    if pending > 0 {
                        let msg = match loc {
                            UiLocale::ZhCn => {
                                format!("扫描完成：发现 {pending} 项未纳管或待同步配置")
                            }
                            UiLocale::EnUs => {
                                format!("Scan complete: {pending} unmanaged or drifted items found")
                            }
                        };
                        this.show_toast_toned(msg, ToastTone::Warning, cx);
                    } else {
                        this.show_toast_toned(
                            loc.tr(
                                "扫描完成：所有客户端配置均已同步",
                                "Scan complete: all client configs in sync",
                            ),
                            ToastTone::Success,
                            cx,
                        );
                    }
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn open_sync_preview_modal(&mut self, distribute: bool, cx: &mut Context<Self>) {
        self.runtime.auto_config_options = if distribute {
            AutoConfigureOptions::distribute()
        } else {
            AutoConfigureOptions::quick_sync()
        };
        self.runtime.auto_config_options.dry_run = true;
        self.recompute_auto_config_plan(cx);
        self.active_modal = Some(ActiveModal::SyncPreview);
        cx.notify();
    }

    pub(super) fn recompute_auto_config_plan(&mut self, cx: &mut Context<Self>) {
        let mut opts = self.runtime.auto_config_options.clone();
        opts.dry_run = true;
        match plan_auto_configure(&self.paths, &self.config, &self.ledger, &opts) {
            Ok(plan) => {
                self.runtime.auto_config_plan = Some(plan);
                self.runtime.modal_error = None;
            }
            Err(err) => {
                self.runtime.auto_config_plan = None;
                self.runtime.modal_error = Some(format!("{err:#}"));
            }
        }
        cx.notify();
    }

    pub(super) fn apply_auto_config_plan(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.runtime.syncing_background {
            return;
        }
        self.runtime.syncing_background = true;
        cx.notify();

        let paths_bg = self.paths.clone();
        let mut opts = self.runtime.auto_config_options.clone();
        opts.dry_run = false;

        let task = cx.background_executor().spawn(async move {
            let locked =
                crate::core::registry::with_locked_registry_and_ledger(&paths_bg, |cfg, ledger| {
                    execute_auto_configure(&paths_bg, cfg, ledger, &opts)
                });
            match locked {
                Ok((rep, cfg, ledger)) => {
                    let report = inspect_host_agents(&paths_bg, &cfg, &ledger);
                    let backups = collect_agent_latest_backups(&paths_bg);
                    let catalog = build_skill_catalog(&paths_bg, &cfg.skills, &cfg.skill_sources);
                    let extra = cfg.enabled_skill_source_paths(&paths_bg);
                    let fp = compute_host_fingerprint_with_extra_dirs(&paths_bg, &extra);
                    Ok((rep, cfg, ledger, report, backups, catalog, fp))
                }
                Err(err) => Err(err),
            }
        });

        cx.spawn_in(window, async move |view, cx| {
            let outcome = task.await;
            let _ = cx.update(|window, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.runtime.syncing_background = false;
                    let loc = this.ui_prefs.locale;
                    match outcome {
                        Ok((auto_rep, cfg, ledger, scan_rep, backups, catalog, fp)) => {
                            this.config = cfg;
                            this.ledger = ledger;
                            this.runtime.scan_report = scan_rep;
                            this.runtime.agent_latest_backups = backups;
                            this.runtime.skill_catalog_snapshot = catalog;
                            this.runtime.skill_catalog.rebuild_managed(
                                &this.paths,
                                &this.config.skills,
                                &this.config.skill_sources,
                            );
                            this.runtime.host_fingerprint = fp;
                            if this.runtime.selected_skill.is_none() {
                                this.runtime.selected_skill =
                                    this.config.skills.keys().next().cloned();
                            }
                            if this.runtime.selected_mcp.is_none() {
                                this.runtime.selected_mcp =
                                    this.config.mcp_servers.keys().next().cloned();
                            }
                            this.push_tray_snapshot();
                            this.close_modal(window, cx);
                            let msg = match loc {
                                UiLocale::ZhCn => format!(
                                    "自动配置完成：导入 {} Skills / {} MCP，修复 {} 项，同步 {} 项",
                                    auto_rep.imported_skills.len(),
                                    auto_rep.imported_mcps.len(),
                                    auto_rep.repaired_items,
                                    auto_rep.synced_skills + auto_rep.synced_mcps
                                ),
                                UiLocale::EnUs => format!(
                                    "Auto-configure done: imported {} Skills / {} MCPs, repaired {}, synced {}",
                                    auto_rep.imported_skills.len(),
                                    auto_rep.imported_mcps.len(),
                                    auto_rep.repaired_items,
                                    auto_rep.synced_skills + auto_rep.synced_mcps
                                ),
                            };
                            this.show_toast_toned(msg, ToastTone::Success, cx);
                        }
                        Err(err) => {
                            this.runtime.modal_error = Some(format!("{err:#}"));
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    pub(super) fn trigger_quick_auto_sync(&mut self, cx: &mut Context<Self>) {
        if self.runtime.syncing_background {
            return;
        }
        self.runtime.syncing_background = true;
        cx.notify();

        let paths_bg = self.paths.clone();
        let task = cx.background_executor().spawn(async move {
            let locked =
                crate::core::registry::with_locked_registry_and_ledger(&paths_bg, |cfg, ledger| {
                    auto_configure_or_sync_all(&paths_bg, cfg, ledger)
                });
            match locked {
                Ok((rep, cfg, ledger)) => {
                    let scan_rep = inspect_host_agents(&paths_bg, &cfg, &ledger);
                    let backups = collect_agent_latest_backups(&paths_bg);
                    let catalog = build_skill_catalog(&paths_bg, &cfg.skills, &cfg.skill_sources);
                    let extra = cfg.enabled_skill_source_paths(&paths_bg);
                    let fp = compute_host_fingerprint_with_extra_dirs(&paths_bg, &extra);
                    Ok((rep, cfg, ledger, scan_rep, backups, catalog, fp))
                }
                Err(err) => Err(err),
            }
        });

        cx.spawn(async move |view, cx| {
            let outcome = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.syncing_background = false;
                let loc = this.ui_prefs.locale;
                match outcome {
                    Ok((rep, cfg, ledger, scan_rep, backups, catalog, fp)) => {
                        this.config = cfg;
                        this.ledger = ledger;
                        this.runtime.scan_report = scan_rep;
                        this.runtime.agent_latest_backups = backups;
                        this.runtime.skill_catalog_snapshot = catalog;
                        this.runtime.skill_catalog.rebuild_managed(
                            &this.paths,
                            &this.config.skills,
                            &this.config.skill_sources,
                        );
                        this.runtime.host_fingerprint = fp;
                        if this.runtime.selected_skill.is_none() {
                            this.runtime.selected_skill = this.config.skills.keys().next().cloned();
                        }
                        if this.runtime.selected_mcp.is_none() {
                            this.runtime.selected_mcp =
                                this.config.mcp_servers.keys().next().cloned();
                        }
                        this.push_tray_snapshot();
                        let total = rep.imported_skills.len()
                            + rep.imported_mcps.len()
                            + rep.repaired_items
                            + rep.synced_skills
                            + rep.synced_mcps;
                        let msg = if total == 0 {
                            loc.tr(
                                "所有客户端均已保持最新同步状态",
                                "All detected clients are already up to date",
                            )
                            .to_string()
                        } else {
                            match loc {
                                UiLocale::ZhCn => format!(
                                    "一键同步完成：导入 {} 项 · 修复 {} 项",
                                    rep.imported_skills.len() + rep.imported_mcps.len(),
                                    rep.repaired_items
                                ),
                                UiLocale::EnUs => format!(
                                    "Quick sync done: imported {} · repaired {}",
                                    rep.imported_skills.len() + rep.imported_mcps.len(),
                                    rep.repaired_items
                                ),
                            }
                        };
                        this.show_toast_toned(msg, ToastTone::Success, cx);
                    }
                    Err(err) => {
                        this.show_toast_toned(
                            format!("{}: {err:#}", loc.tr("同步失败", "Sync failed")),
                            ToastTone::Error,
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn import_unmanaged_assets(
        &mut self,
        scope: Option<AgentId>,
        cx: &mut Context<Self>,
    ) {
        if self.runtime.syncing_background {
            return;
        }
        self.runtime.syncing_background = true;
        cx.notify();

        let paths_bg = self.paths.clone();
        let task = cx.background_executor().spawn(async move {
            let locked =
                crate::core::registry::with_locked_registry_and_ledger(&paths_bg, |cfg, ledger| {
                    scan_host_agents(&paths_bg, cfg, ledger, Some(scope))
                });
            match locked {
                Ok((report, cfg, ledger)) => {
                    let backups = collect_agent_latest_backups(&paths_bg);
                    let catalog = build_skill_catalog(&paths_bg, &cfg.skills, &cfg.skill_sources);
                    let extra = cfg.enabled_skill_source_paths(&paths_bg);
                    let fp = compute_host_fingerprint_with_extra_dirs(&paths_bg, &extra);
                    Ok((report, cfg, ledger, backups, catalog, fp))
                }
                Err(err) => Err(err),
            }
        });

        cx.spawn(async move |view, cx| {
            let outcome = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.syncing_background = false;
                let loc = this.ui_prefs.locale;
                match outcome {
                    Ok((report, cfg, ledger, backups, catalog, fp)) => {
                        let s_cnt = report.imported_skills.len();
                        let m_cnt = report.imported_mcps.len();
                        let conflicts = report.skipped_conflicts.len();
                        this.config = cfg;
                        this.ledger = ledger;
                        if this.runtime.selected_skill.is_none() {
                            this.runtime.selected_skill = this.config.skills.keys().next().cloned();
                        }
                        if this.runtime.selected_mcp.is_none() {
                            this.runtime.selected_mcp =
                                this.config.mcp_servers.keys().next().cloned();
                        }
                        this.runtime.scan_report = report;
                        this.runtime.agent_latest_backups = backups;
                        this.runtime.skill_catalog_snapshot = catalog;
                        this.runtime.skill_catalog.rebuild_managed(
                            &this.paths,
                            &this.config.skills,
                            &this.config.skill_sources,
                        );
                        this.runtime.host_fingerprint = fp;
                        this.push_tray_snapshot();

                        let msg = match (loc, conflicts > 0) {
                            (UiLocale::ZhCn, false) => {
                                format!("已导入 {s_cnt} 项 Skills 与 {m_cnt} 项 MCP 服务")
                            }
                            (UiLocale::ZhCn, true) => {
                                format!(
                                    "已导入 {s_cnt} Skills / {m_cnt} MCP（跳过 {conflicts} 项同名冲突）"
                                )
                            }
                            (UiLocale::EnUs, false) => {
                                format!("Imported {s_cnt} Skills and {m_cnt} MCP servers")
                            }
                            (UiLocale::EnUs, true) => {
                                format!(
                                    "Imported {s_cnt} Skills / {m_cnt} MCPs ({conflicts} conflicts skipped)"
                                )
                            }
                        };
                        this.show_toast_toned(
                            msg,
                            if conflicts > 0 {
                                ToastTone::Warning
                            } else {
                                ToastTone::Success
                            },
                            cx,
                        );
                    }
                    Err(err) => this.show_toast_toned(
                        format!("{}: {err}", loc.tr("导入失败", "Import failed")),
                        ToastTone::Error,
                        cx,
                    ),
                }
            });
        })
        .detach();
    }

    pub(super) fn cycle_skill_agent_filter(&mut self, cx: &mut Context<Self>) {
        let detected: Vec<AgentId> = self
            .detected_agent_set()
            .into_iter()
            .filter(|a| a.supports_skills())
            .collect();
        self.runtime.skill_agent_filter = match self.runtime.skill_agent_filter {
            AgentFilter::All => AgentFilter::DetectedOnly,
            AgentFilter::DetectedOnly => detected
                .first()
                .copied()
                .map(AgentFilter::Specific)
                .unwrap_or(AgentFilter::All),
            AgentFilter::Specific(cur) => {
                if let Some(pos) = detected.iter().position(|&a| a == cur) {
                    detected
                        .get(pos + 1)
                        .copied()
                        .map(AgentFilter::Specific)
                        .unwrap_or(AgentFilter::All)
                } else {
                    AgentFilter::All
                }
            }
        };
        cx.notify();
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
                self.rebuild_local_caches();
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
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(err) => self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx),
        }
    }

    pub(super) fn toggle_skill_universal(
        &mut self,
        skill_id: &str,
        universal: bool,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let current_agents = self
            .config
            .skills
            .get(skill_id)
            .map(|e| e.agents.clone())
            .unwrap_or_default();
        match set_skill_targets(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            skill_id,
            universal,
            current_agents,
        ) {
            Ok(_) => {
                self.rebuild_local_caches();
                let msg = match (loc, universal) {
                    (UiLocale::ZhCn, true) => {
                        format!("`{skill_id}` 已挂载至通用目录 ~/.agents/skills")
                    }
                    (UiLocale::ZhCn, false) => {
                        format!("`{skill_id}` 已从通用目录 ~/.agents/skills 卸载")
                    }
                    (UiLocale::EnUs, true) => {
                        format!("Mounted `{skill_id}` in universal ~/.agents/skills")
                    }
                    (UiLocale::EnUs, false) => {
                        format!("Unmounted `{skill_id}` from universal ~/.agents/skills")
                    }
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(err) => self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx),
        }
    }

    pub(super) fn batch_set_skill_targets(
        &mut self,
        skill_id: &str,
        universal: bool,
        agents: BTreeSet<AgentId>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let count = agents.len();
        match set_skill_targets(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            skill_id,
            universal,
            agents,
        ) {
            Ok(_) => {
                self.rebuild_local_caches();
                let msg = if count == 0 && !universal {
                    match loc {
                        UiLocale::ZhCn => format!("已在全部客户端停用 `{skill_id}`"),
                        UiLocale::EnUs => format!("Disabled `{skill_id}` on all clients"),
                    }
                } else {
                    match loc {
                        UiLocale::ZhCn => {
                            format!("已为全部 {count} 个已检出客户端与通用目录启用 `{skill_id}`")
                        }
                        UiLocale::EnUs => {
                            format!(
                                "Enabled `{skill_id}` across {count} detected clients + universal dir"
                            )
                        }
                    }
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(err) => self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx),
        }
    }

    pub(super) fn adopt_external_skill_ui(
        &mut self,
        source_dir: &Path,
        skill_id: &str,
        mode: AdoptMode,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let policy = self.config.settings.mount_policy;
        let res = adopt_external_skill(
            &self.paths,
            &mut self.config.skills,
            &self.config.skill_sources,
            &mut self.ledger.skill_mounts,
            &mut self.ledger.managed_skills,
            policy,
            source_dir,
            Some(skill_id),
            mode,
            None,
        );
        match res {
            Ok(adopted) => {
                let _ = self.ledger.save(&self.paths);
                let _ = self.config.save(&self.paths);
                self.runtime.selected_skill = Some(adopted.skill_id.clone());
                self.runtime.selected_external_skill = None;
                self.rebuild_local_caches();
                let msg = match (loc, mode) {
                    (UiLocale::ZhCn, AdoptMode::LinkInPlace) => {
                        format!("已原位纳管外部技能 `{}`", adopted.skill_id)
                    }
                    (UiLocale::ZhCn, AdoptMode::CopyToStore) => {
                        format!("已复制技能 `{}` 至 Preen 统一仓库", adopted.skill_id)
                    }
                    (UiLocale::EnUs, AdoptMode::LinkInPlace) => {
                        format!("Adopted external skill `{}` in-place", adopted.skill_id)
                    }
                    (UiLocale::EnUs, AdoptMode::CopyToStore) => {
                        format!("Imported `{}` into Preen unified store", adopted.skill_id)
                    }
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(err) => self.show_toast_toned(format!("{err:#}"), ToastTone::Error, cx),
        }
    }

    pub(super) fn consolidate_skill_to_store_ui(&mut self, skill_id: &str, cx: &mut Context<Self>) {
        if self.runtime.syncing_background {
            return;
        }
        self.runtime.syncing_background = true;
        cx.notify();

        let paths_bg = self.paths.clone();
        let sid = skill_id.to_string();
        let task = cx.background_executor().spawn(async move {
            let sid_inner = sid.clone();
            let locked =
                crate::core::registry::with_locked_registry_and_ledger(&paths_bg, |cfg, ledger| {
                    consolidate_skill_to_standard_store(&paths_bg, cfg, ledger, &sid_inner)
                });
            match locked {
                Ok((changed, cfg, ledger)) => {
                    let report = inspect_host_agents(&paths_bg, &cfg, &ledger);
                    let backups = collect_agent_latest_backups(&paths_bg);
                    let catalog = build_skill_catalog(&paths_bg, &cfg.skills, &cfg.skill_sources);
                    let extra = cfg.enabled_skill_source_paths(&paths_bg);
                    let fp = compute_host_fingerprint_with_extra_dirs(&paths_bg, &extra);
                    Ok((sid, changed, cfg, ledger, report, backups, catalog, fp))
                }
                Err(err) => Err(err),
            }
        });

        cx.spawn(async move |view, cx| {
            let outcome = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.syncing_background = false;
                let loc = this.ui_prefs.locale;
                match outcome {
                    Ok((sid, changed, cfg, ledger, scan_rep, backups, catalog, fp)) => {
                        this.config = cfg;
                        this.ledger = ledger;
                        this.runtime.scan_report = scan_rep;
                        this.runtime.agent_latest_backups = backups;
                        this.runtime.skill_catalog_snapshot = catalog;
                        this.runtime.skill_catalog.rebuild_managed(
                            &this.paths,
                            &this.config.skills,
                            &this.config.skill_sources,
                        );
                        this.runtime.host_fingerprint = fp;
                        this.push_tray_snapshot();
                        let msg = match (loc, changed) {
                            (UiLocale::ZhCn, true) => {
                                format!(
                                    "已将 `{sid}` 迁入标准目录 ~/.agents/skills 并更新客户端链接"
                                )
                            }
                            (UiLocale::ZhCn, false) => {
                                format!("`{sid}` 已位于标准目录 ~/.agents/skills")
                            }
                            (UiLocale::EnUs, true) => {
                                format!("Moved `{sid}` into ~/.agents/skills and relinked clients")
                            }
                            (UiLocale::EnUs, false) => {
                                format!("`{sid}` is already stored in ~/.agents/skills")
                            }
                        };
                        this.show_toast_toned(msg, ToastTone::Success, cx);
                    }
                    Err(err) => {
                        this.show_toast_toned(format!("{err:#}"), ToastTone::Error, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn consolidate_all_skills_to_store_ui(&mut self, cx: &mut Context<Self>) {
        if self.runtime.syncing_background {
            return;
        }
        self.runtime.syncing_background = true;
        cx.notify();

        let paths_bg = self.paths.clone();
        let task = cx.background_executor().spawn(async move {
            let locked =
                crate::core::registry::with_locked_registry_and_ledger(&paths_bg, |cfg, ledger| {
                    consolidate_all_external_skills_to_store(&paths_bg, cfg, ledger)
                });
            match locked {
                Ok((rep, cfg, ledger)) => {
                    let report = inspect_host_agents(&paths_bg, &cfg, &ledger);
                    let backups = collect_agent_latest_backups(&paths_bg);
                    let catalog = build_skill_catalog(&paths_bg, &cfg.skills, &cfg.skill_sources);
                    let extra = cfg.enabled_skill_source_paths(&paths_bg);
                    let fp = compute_host_fingerprint_with_extra_dirs(&paths_bg, &extra);
                    Ok((rep, cfg, ledger, report, backups, catalog, fp))
                }
                Err(err) => Err(err),
            }
        });

        cx.spawn(async move |view, cx| {
            let outcome = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.syncing_background = false;
                let loc = this.ui_prefs.locale;
                match outcome {
                    Ok((rep, cfg, ledger, scan_rep, backups, catalog, fp)) => {
                        this.config = cfg;
                        this.ledger = ledger;
                        this.runtime.scan_report = scan_rep;
                        this.runtime.agent_latest_backups = backups;
                        this.runtime.skill_catalog_snapshot = catalog;
                        this.runtime.skill_catalog.rebuild_managed(
                            &this.paths,
                            &this.config.skills,
                            &this.config.skill_sources,
                        );
                        this.runtime.host_fingerprint = fp;
                        this.push_tray_snapshot();
                        let cnt = rep.migrated_skills.len();
                        let msg = match (loc, cnt > 0) {
                            (UiLocale::ZhCn, true) => {
                                format!("已将 {cnt} 项外部链接技能迁入标准目录 ~/.agents/skills")
                            }
                            (UiLocale::ZhCn, false) => {
                                "所有技能均已位于标准目录 ~/.agents/skills".to_string()
                            }
                            (UiLocale::EnUs, true) => {
                                format!("Consolidated {cnt} external skills into ~/.agents/skills")
                            }
                            (UiLocale::EnUs, false) => {
                                "All skills are already stored in ~/.agents/skills".to_string()
                            }
                        };
                        this.show_toast_toned(msg, ToastTone::Success, cx);
                    }
                    Err(err) => {
                        this.show_toast_toned(format!("{err:#}"), ToastTone::Error, cx);
                    }
                }
            });
        })
        .detach();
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
                self.rebuild_local_caches();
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
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(err) => self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx),
        }
    }

    pub(super) fn batch_set_mcp_agents(
        &mut self,
        server_id: &str,
        agents: BTreeSet<AgentId>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let count = agents.len();
        match set_mcp_agents(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            server_id,
            agents,
        ) {
            Ok(warnings) => {
                self.rebuild_local_caches();
                let msg = if count == 0 {
                    match loc {
                        UiLocale::ZhCn => format!("已在全部客户端停用 `{server_id}`"),
                        UiLocale::EnUs => format!("Disconnected `{server_id}` from all clients"),
                    }
                } else {
                    match loc {
                        UiLocale::ZhCn => format!("已为 {count} 个已检出客户端启用 `{server_id}`"),
                        UiLocale::EnUs => {
                            format!("Enabled `{server_id}` across {count} detected clients")
                        }
                    }
                };
                self.show_toast_toned(
                    msg,
                    if warnings.is_empty() {
                        ToastTone::Success
                    } else {
                        ToastTone::Warning
                    },
                    cx,
                );
            }
            Err(err) => self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx),
        }
    }

    pub(super) fn open_agent_batch_modal(
        &mut self,
        agent: AgentId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.batch_search_input.update(cx, |i, cx| i.clear(cx));
        self.runtime.agent_batch_tab = if agent.supports_skills() {
            AgentBatchTab::Skills
        } else {
            AgentBatchTab::Mcp
        };
        self.runtime.agent_batch_status_filter = SkillListFilter::All;
        self.active_modal = Some(ActiveModal::AgentBatch(agent));
        self.batch_search_input
            .update(cx, |i, cx| i.focus(window, cx));
        cx.notify();
    }

    pub(super) fn batch_toggle_all_skills_for_agent(
        &mut self,
        agent: AgentId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let ids: Vec<String> = self.config.skills.keys().cloned().collect();
        let targets: BTreeSet<AgentId> = [agent].into_iter().collect();
        let mut changed = 0usize;
        for id in ids {
            if set_skill_agents_enabled(
                &self.paths,
                &mut self.config,
                &mut self.ledger,
                &id,
                &targets,
                enabled,
            )
            .is_ok()
            {
                changed += 1;
            }
        }
        self.rebuild_local_caches();
        let msg = match (loc, enabled) {
            (UiLocale::ZhCn, true) => {
                format!(
                    "已在 {} 上启用全部 {changed} 项 Skills",
                    agent.display_name()
                )
            }
            (UiLocale::ZhCn, false) => {
                format!(
                    "已在 {} 上停用全部 {changed} 项 Skills",
                    agent.display_name()
                )
            }
            (UiLocale::EnUs, true) => {
                format!("Enabled all {changed} Skills on {}", agent.display_name())
            }
            (UiLocale::EnUs, false) => {
                format!("Disabled all {changed} Skills on {}", agent.display_name())
            }
        };
        self.show_toast_toned(msg, ToastTone::Success, cx);
    }

    pub(super) fn batch_toggle_all_mcps_for_agent(
        &mut self,
        agent: AgentId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let ids: Vec<(String, McpTransport)> = self
            .config
            .mcp_servers
            .iter()
            .map(|(k, v)| (k.clone(), v.transport))
            .collect();
        let targets: BTreeSet<AgentId> = [agent].into_iter().collect();
        let mut changed = 0usize;
        for (id, tr) in ids {
            if enabled && tr == McpTransport::Sse && !agent.supports_sse() {
                continue;
            }
            if set_mcp_agents_enabled(
                &self.paths,
                &mut self.config,
                &mut self.ledger,
                &id,
                &targets,
                enabled,
            )
            .is_ok()
            {
                changed += 1;
            }
        }
        self.rebuild_local_caches();
        let msg = match (loc, enabled) {
            (UiLocale::ZhCn, true) => {
                format!(
                    "已在 {} 上接入全部 {changed} 项 MCP 服务",
                    agent.display_name()
                )
            }
            (UiLocale::ZhCn, false) => {
                format!(
                    "已在 {} 上移除全部 {changed} 项 MCP 服务",
                    agent.display_name()
                )
            }
            (UiLocale::EnUs, true) => {
                format!(
                    "Enabled all {changed} MCP servers on {}",
                    agent.display_name()
                )
            }
            (UiLocale::EnUs, false) => {
                format!(
                    "Disconnected all {changed} MCP servers on {}",
                    agent.display_name()
                )
            }
        };
        self.show_toast_toned(msg, ToastTone::Success, cx);
    }

    pub(super) fn restore_agent_latest_backup(&mut self, agent: AgentId, cx: &mut Context<Self>) {
        match adapter_for(agent).restore_backup(&self.paths) {
            Ok(_) => {
                self.rebuild_local_caches();
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已恢复 {} 的最近备份快照", agent.display_name()),
                    UiLocale::EnUs => {
                        format!("Restored latest snapshot for {}", agent.display_name())
                    }
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(err) => self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx),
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
        let info =
            inspect_skill_detailed(&self.paths, skill_id, &entry, &self.config.skill_sources)
                .inspection;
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
            self.rebuild_local_caches();
        }
        let msg = match self.ui_prefs.locale {
            UiLocale::ZhCn => format!("已更新技能 `{skill_id}` 元信息"),
            UiLocale::EnUs => format!("Updated metadata for `{skill_id}`"),
        };
        self.close_modal(window, cx);
        self.show_toast_toned(msg, ToastTone::Success, cx);
    }

    pub(super) fn trigger_git_skill_pull(&mut self, skill_id: String, cx: &mut Context<Self>) {
        if self.runtime.pulling_git_skill.is_some() {
            return;
        }
        self.runtime.pulling_git_skill = Some(skill_id.clone());
        cx.notify();

        let paths_bg = self.paths.clone();
        let mut config_bg = self.config.clone();
        let mut ledger_bg = self.ledger.clone();
        let sid_bg = skill_id.clone();

        let task = cx.background_executor().spawn(async move {
            let res = update_managed_git_skill(&paths_bg, &mut config_bg, &mut ledger_bg, &sid_bg);
            (res, config_bg, ledger_bg)
        });

        cx.spawn(async move |view, cx| {
            let (res, updated_cfg, updated_ledger) = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.pulling_git_skill = None;
                let loc = this.ui_prefs.locale;
                match res {
                    Ok(Some(sha)) => {
                        this.config = updated_cfg;
                        this.ledger = updated_ledger;
                        this.rebuild_local_caches();
                        let msg = match loc {
                            UiLocale::ZhCn => format!("`{skill_id}` 已更新至最新提交 {sha}"),
                            UiLocale::EnUs => format!("`{skill_id}` updated to commit {sha}"),
                        };
                        this.show_toast_toned(msg, ToastTone::Success, cx);
                    }
                    Ok(None) => {
                        let msg = match loc {
                            UiLocale::ZhCn => format!("`{skill_id}` 当前已是上游最新版本"),
                            UiLocale::EnUs => format!("`{skill_id}` is already up to date"),
                        };
                        this.show_toast_toned(msg, ToastTone::Info, cx);
                    }
                    Err(err) => {
                        this.show_toast_toned(format!("{err:#}"), ToastTone::Error, cx);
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
                            this.runtime.selected_external_skill = None;
                            this.active_view = PrimaryView::Skills;
                            this.active_modal = None;
                            this.runtime.modal_error = None;
                            this.rebuild_local_caches();
                            let msg = match this.ui_prefs.locale {
                                UiLocale::ZhCn => format!("已从 Git 拉取技能 `{skill_id}`"),
                                UiLocale::EnUs => format!("Imported Git skill `{skill_id}`"),
                            };
                            this.show_toast_toned(msg, ToastTone::Success, cx);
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
                self.runtime.selected_external_skill = None;
                self.active_view = PrimaryView::Skills;
                self.rebuild_local_caches();
                self.close_modal(window, cx);
                let msg = match loc {
                    UiLocale::ZhCn => format!("技能 `{skill_id}` 已入库"),
                    UiLocale::EnUs => format!("Skill `{skill_id}` added"),
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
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
            let _ = view.update(cx, |this, cx| {
                this.push_tray_snapshot();
                cx.notify();
            });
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
                    let msg = crate::i18n::localize_updater_message(
                        &format!("{err:#}"),
                        this.ui_prefs.locale,
                    );
                    this.show_toast_toned(msg, ToastTone::Error, cx);
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn trigger_update_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.updater.restart() {
            Ok(()) => {
                self.quit_desktop(window, cx);
            }
            Err(err) => {
                let msg = crate::i18n::localize_updater_message(
                    &format!("{err:#}"),
                    self.ui_prefs.locale,
                );
                self.show_toast_toned(msg, ToastTone::Error, cx);
            }
        }
    }

    pub(super) fn open_mcp_editor(
        &mut self,
        editing_id: Option<String>,
        start_paste_json: bool,
        cx: &mut Context<Self>,
    ) {
        self.runtime.modal_error = None;
        self.runtime.mcp_draft_probe = None;
        self.runtime.mcp_draft_probing = false;
        self.runtime.mcp_kv_editing_index = None;
        self.mcp_kv_key_input.update(cx, |i, cx| i.clear(cx));
        self.mcp_kv_val_input.update(cx, |i, cx| i.clear(cx));
        self.mcp_json_input.update(cx, |i, cx| i.clear(cx));

        if let Some(ref id) = editing_id
            && let Some(entry) = self.config.mcp_servers.get(id).cloned()
        {
            self.runtime.mcp_editor_mode = McpEditorMode::Form;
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
            self.runtime.mcp_kv_rows = KeyValueDraftRow::from_map(kv_map);
        } else {
            self.runtime.mcp_editor_mode = if start_paste_json {
                McpEditorMode::PasteJson
            } else {
                McpEditorMode::Form
            };
            self.runtime.mcp_modal_transport = McpTransport::Stdio;
            self.runtime.mcp_kv_rows.clear();
            self.runtime.mcp_enable_all_detected = true;
            self.mcp_id_input.update(cx, |i, cx| i.clear(cx));
            self.mcp_command_input.update(cx, |i, cx| i.clear(cx));
            self.mcp_args_input.update(cx, |i, cx| i.clear(cx));
            self.mcp_url_input.update(cx, |i, cx| i.clear(cx));
        }
        self.active_modal = Some(ActiveModal::McpEditor { editing_id });
        cx.notify();
    }

    pub(super) fn begin_edit_mcp_kv_row(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.runtime.mcp_kv_rows.get(idx).cloned() {
            self.runtime.mcp_kv_editing_index = Some(idx);
            self.mcp_kv_key_input
                .update(cx, |i, cx| i.set_text(&row.key, cx));
            self.mcp_kv_val_input
                .update(cx, |i, cx| i.set_text(&row.value, cx));
            cx.notify();
        }
    }

    pub(super) fn commit_mcp_kv_row(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let k = self.mcp_kv_key_input.read(cx).text().trim().to_string();
        let v = self.mcp_kv_val_input.read(cx).text().trim().to_string();
        if k.is_empty() {
            if !v.is_empty() {
                self.runtime.modal_error =
                    Some(loc.tr("键名不能为空", "Key name cannot be empty").into());
                cx.notify();
            }
            return;
        }
        let secret = KeyValueDraftRow::is_secret_key(&k);
        let row = KeyValueDraftRow {
            key: k.clone(),
            value: v,
            secret,
        };
        if let Some(edit_idx) = self.runtime.mcp_kv_editing_index.take()
            && edit_idx < self.runtime.mcp_kv_rows.len()
        {
            self.runtime.mcp_kv_rows[edit_idx] = row;
        } else if let Some(existing) = self.runtime.mcp_kv_rows.iter_mut().find(|r| r.key == k) {
            existing.value = row.value;
            existing.secret = row.secret;
        } else {
            self.runtime.mcp_kv_rows.push(row);
        }
        self.mcp_kv_key_input.update(cx, |i, cx| i.clear(cx));
        self.mcp_kv_val_input.update(cx, |i, cx| i.clear(cx));
        self.runtime.modal_error = None;
        cx.notify();
    }

    fn build_mcp_draft_entry(
        &mut self,
        preserved_agents: BTreeSet<AgentId>,
        cx: &mut Context<Self>,
    ) -> Result<McpServerEntry, String> {
        // Auto-commit any pending key/val text sitting in the inline KV bar
        if !self.mcp_kv_key_input.read(cx).text().trim().is_empty() {
            self.commit_mcp_kv_row(cx);
        }
        let loc = self.ui_prefs.locale;
        let parsed_kv = KeyValueDraftRow::to_map_localized(&self.runtime.mcp_kv_rows, loc)?;
        let transport = self.runtime.mcp_modal_transport;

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
        entry.validate().map_err(|e| format!("{e:#}"))?;
        Ok(entry)
    }

    pub(super) fn trigger_mcp_draft_probe(&mut self, cx: &mut Context<Self>) {
        if self.runtime.mcp_draft_probing {
            return;
        }
        let draft = match self.build_mcp_draft_entry(BTreeSet::new(), cx) {
            Ok(e) => e,
            Err(err) => {
                self.runtime.modal_error = Some(err);
                cx.notify();
                return;
            }
        };
        let sid = {
            let raw = self.mcp_id_input.read(cx).text().trim().to_string();
            if raw.is_empty() {
                "draft-mcp".to_string()
            } else {
                raw
            }
        };
        self.runtime.modal_error = None;
        self.runtime.mcp_draft_probing = true;
        self.runtime.mcp_draft_probe = None;
        cx.notify();

        let task = cx
            .background_executor()
            .spawn(async move { probe_mcp_server(&sid, &draft, Duration::from_secs(8)) });
        cx.spawn(async move |view, cx| {
            let report = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.mcp_draft_probing = false;
                this.runtime.mcp_draft_probe = Some(report);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn submit_mcp_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let is_edit = matches!(
            self.active_modal,
            Some(ActiveModal::McpEditor {
                editing_id: Some(_)
            })
        );

        // Mode B: Paste JSON snippet (supports 1 or multiple servers)
        if !is_edit && self.runtime.mcp_editor_mode == McpEditorMode::PasteJson {
            let raw = self.mcp_json_input.read(cx).text();
            if raw.trim().is_empty() {
                self.runtime.modal_error = Some(
                    loc.tr(
                        "请粘贴有效的 MCP JSON 配置片段",
                        "Please paste a valid MCP JSON snippet",
                    )
                    .into(),
                );
                cx.notify();
                return;
            }
            let parsed = match parse_mcp_json_snippet(&raw) {
                Ok(m) => m,
                Err(err) => {
                    self.runtime.modal_error = Some(format!("{err:#}"));
                    cx.notify();
                    return;
                }
            };
            let detected = self.detected_agent_set();
            let enable_all = self.runtime.mcp_enable_all_detected;
            let mut imported_ids = Vec::new();
            for (server_id, mut entry) in parsed {
                if enable_all {
                    entry.agents = detected
                        .iter()
                        .copied()
                        .filter(|a| {
                            a.supports_mcp()
                                && (entry.transport != McpTransport::Sse || a.supports_sse())
                        })
                        .collect();
                }
                if let Err(err) = upsert_managed_mcp(
                    &self.paths,
                    &mut self.config,
                    &mut self.ledger,
                    &server_id,
                    entry,
                ) {
                    self.runtime.modal_error = Some(format!("{err:#}"));
                    cx.notify();
                    return;
                }
                imported_ids.push(server_id);
            }
            if let Some(first) = imported_ids.first() {
                self.runtime.selected_mcp = Some(first.clone());
            }
            self.active_view = PrimaryView::Mcp;
            self.rebuild_local_caches();
            self.close_modal(window, cx);
            let msg = match loc {
                UiLocale::ZhCn => format!("已从 JSON 导入 {} 项 MCP 服务", imported_ids.len()),
                UiLocale::EnUs => {
                    format!("Imported {} MCP server(s) from JSON", imported_ids.len())
                }
            };
            self.show_toast_toned(msg, ToastTone::Success, cx);
            return;
        }

        // Mode A: Structured Form Editor
        let server_id = self.mcp_id_input.read(cx).text().trim().to_string();
        if server_id.is_empty() {
            self.runtime.modal_error = Some(
                loc.tr("请输入 MCP 服务标识名称", "Please enter an MCP server ID")
                    .into(),
            );
            cx.notify();
            return;
        }

        let target_agents = if let Some(existing) = self.config.mcp_servers.get(&server_id) {
            existing.agents.clone()
        } else if self.runtime.mcp_enable_all_detected {
            let tr = self.runtime.mcp_modal_transport;
            self.detected_agent_set()
                .into_iter()
                .filter(|a| a.supports_mcp() && (tr != McpTransport::Sse || a.supports_sse()))
                .collect()
        } else {
            BTreeSet::new()
        };

        let entry = match self.build_mcp_draft_entry(target_agents, cx) {
            Ok(e) => e,
            Err(err) => {
                self.runtime.modal_error = Some(err);
                cx.notify();
                return;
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
                self.rebuild_local_caches();
                self.close_modal(window, cx);
                let msg = match loc {
                    UiLocale::ZhCn => format!("已保存 MCP 服务 `{server_id}`"),
                    UiLocale::EnUs => format!("Saved MCP server `{server_id}`"),
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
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
                self.rebuild_local_caches();
                self.close_modal(window, cx);
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已移除技能 `{skill_id}`"),
                    UiLocale::EnUs => format!("Removed skill `{skill_id}`"),
                };
                self.show_toast_toned(msg, ToastTone::Info, cx);
            }
            Err(err) => {
                self.close_modal(window, cx);
                self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx);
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
                self.rebuild_local_caches();
                self.close_modal(window, cx);
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已移除 MCP 服务 `{server_id}`"),
                    UiLocale::EnUs => format!("Removed MCP server `{server_id}`"),
                };
                self.show_toast_toned(msg, ToastTone::Info, cx);
            }
            Err(err) => {
                self.close_modal(window, cx);
                self.show_toast_toned(format!("Error: {err}"), ToastTone::Error, cx);
            }
        }
    }

    pub(super) fn open_provider_editor(
        &mut self,
        editing_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.runtime.modal_error = None;
        if let Some(ref pid) = editing_id
            && let Some(pcfg) = self.config.providers.get(pid).cloned()
        {
            self.provider_id_input
                .update(cx, |i, cx| i.set_text(pid, cx));
            self.provider_name_input
                .update(cx, |i, cx| i.set_text(&pcfg.name, cx));
            self.provider_hours_input.update(cx, |i, cx| {
                i.set_text(&pcfg.window_hours.to_string(), cx);
            });
            self.provider_probe_input.update(cx, |i, cx| {
                i.set_text(pcfg.probe_command.as_deref().unwrap_or(""), cx);
            });
            self.provider_notes_input.update(cx, |i, cx| {
                i.set_text(pcfg.notes.as_deref().unwrap_or(""), cx);
            });
            self.runtime.provider_draft_window = pcfg.window_kind;
            self.runtime.provider_draft_agents = pcfg.bound_agents;
        } else {
            self.provider_id_input.update(cx, |i, cx| i.clear(cx));
            self.provider_name_input.update(cx, |i, cx| i.clear(cx));
            self.provider_hours_input
                .update(cx, |i, cx| i.set_text("5", cx));
            self.provider_probe_input.update(cx, |i, cx| i.clear(cx));
            self.provider_notes_input.update(cx, |i, cx| i.clear(cx));
            self.runtime.provider_draft_window = QuotaWindowKind::Rolling;
            self.runtime.provider_draft_agents = self
                .runtime
                .agent_inventory
                .items
                .iter()
                .filter(|i| i.presence == AgentPresence::Installed)
                .map(|i| i.id)
                .collect();
        }
        self.active_modal = Some(ActiveModal::ProviderEditor { editing_id });
        cx.notify();
    }

    pub(super) fn submit_provider_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let editing_id = match &self.active_modal {
            Some(ActiveModal::ProviderEditor { editing_id }) => editing_id.clone(),
            _ => return,
        };
        let pid = editing_id
            .clone()
            .unwrap_or_else(|| self.provider_id_input.read(cx).text().trim().to_string());
        if pid.is_empty() {
            self.runtime.modal_error = Some(
                loc.tr(
                    "请输入供应商唯一标识（如 my-provider）",
                    "Please enter a provider ID",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if let Err(e) = validate_safe_slug(&pid) {
            self.runtime.modal_error = Some(e.to_string());
            cx.notify();
            return;
        }
        if editing_id.is_none() && self.config.providers.contains_key(&pid) {
            self.runtime.modal_error = Some(match loc {
                UiLocale::ZhCn => format!("供应商 `{pid}` 已存在，请使用编辑或更换标识"),
                UiLocale::EnUs => format!("Provider `{pid}` already exists"),
            });
            cx.notify();
            return;
        }
        let raw_name = self.provider_name_input.read(cx).text();
        let name = if raw_name.trim().is_empty() {
            pid.clone()
        } else {
            raw_name.trim().to_string()
        };
        let hours: u32 = self
            .provider_hours_input
            .read(cx)
            .text()
            .trim()
            .parse::<u32>()
            .unwrap_or(5)
            .max(1);
        let probe_raw = self.provider_probe_input.read(cx).text();
        let probe_command = (!probe_raw.trim().is_empty()).then(|| probe_raw.trim().to_string());
        let notes_raw = self.provider_notes_input.read(cx).text();
        let notes = (!notes_raw.trim().is_empty()).then(|| notes_raw.trim().to_string());
        let enabled = self
            .config
            .providers
            .get(&pid)
            .map(|p| p.enabled)
            .unwrap_or(true);

        self.config.providers.insert(
            pid.clone(),
            ProviderConfig {
                name: name.clone(),
                window_kind: self.runtime.provider_draft_window,
                window_hours: hours,
                bound_agents: self.runtime.provider_draft_agents.clone(),
                probe_command,
                enabled,
                notes,
            },
        );
        if let Err(e) = self.config.save(&self.paths) {
            self.runtime.modal_error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        self.runtime.selected_provider = Some(pid.clone());
        self.active_view = PrimaryView::Providers;
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已保存供应商 `{name}` (`{pid}`)"),
                UiLocale::EnUs => format!("Saved provider `{name}` (`{pid}`)"),
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn confirm_remove_provider(
        &mut self,
        provider_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.config.providers.remove(provider_id);
        self.config.models.retain(|_, m| m.provider != provider_id);
        let _ = self.config.save(&self.paths);
        self.runtime.selected_provider = self.config.providers.keys().next().cloned();
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        let msg = match self.ui_prefs.locale {
            UiLocale::ZhCn => format!("已移除供应商 `{provider_id}` 及其关联模型"),
            UiLocale::EnUs => format!("Removed provider `{provider_id}` and its models"),
        };
        self.show_toast_toned(msg, ToastTone::Info, cx);
    }

    pub(super) fn open_model_editor(
        &mut self,
        provider_id: String,
        editing_model_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.runtime.modal_error = None;
        if let Some(ref mid) = editing_model_id
            && let Some(mcfg) = self.config.models.get(mid).cloned()
        {
            self.model_id_input.update(cx, |i, cx| i.set_text(mid, cx));
            self.model_name_input.update(cx, |i, cx| {
                i.set_text(mcfg.display_name.as_deref().unwrap_or(""), cx);
            });
            let roles_csv = mcfg.roles.join(", ");
            self.model_roles_input
                .update(cx, |i, cx| i.set_text(&roles_csv, cx));
            self.model_priority_input.update(cx, |i, cx| {
                i.set_text(&mcfg.priority.to_string(), cx);
            });
            self.runtime.model_draft_agents = mcfg.preferred_agents.into_iter().collect();
        } else {
            self.model_id_input.update(cx, |i, cx| i.clear(cx));
            self.model_name_input.update(cx, |i, cx| i.clear(cx));
            self.model_roles_input.update(cx, |i, cx| i.clear(cx));
            self.model_priority_input
                .update(cx, |i, cx| i.set_text("80", cx));
            self.runtime.model_draft_agents = BTreeSet::new();
        }
        self.active_modal = Some(ActiveModal::ModelEditor {
            provider_id,
            editing_model_id,
        });
        cx.notify();
    }

    pub(super) fn submit_model_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let (provider_id, editing_model_id) = match &self.active_modal {
            Some(ActiveModal::ModelEditor {
                provider_id,
                editing_model_id,
            }) => (provider_id.clone(), editing_model_id.clone()),
            _ => return,
        };
        let mid = editing_model_id
            .clone()
            .unwrap_or_else(|| self.model_id_input.read(cx).text().trim().to_string());
        if mid.is_empty() {
            self.runtime.modal_error = Some(
                loc.tr("请输入模型标识 ID", "Please enter a model ID")
                    .into(),
            );
            cx.notify();
            return;
        }
        if let Err(e) = validate_model_id(&mid) {
            self.runtime.modal_error = Some(e.to_string());
            cx.notify();
            return;
        }
        if editing_model_id.is_none() && self.config.models.contains_key(&mid) {
            self.runtime.modal_error = Some(match loc {
                UiLocale::ZhCn => format!("模型 `{mid}` 已存在"),
                UiLocale::EnUs => format!("Model `{mid}` already exists"),
            });
            cx.notify();
            return;
        }
        let name_raw = self.model_name_input.read(cx).text();
        let display_name = (!name_raw.trim().is_empty()).then(|| name_raw.trim().to_string());
        let roles: Vec<String> = self
            .model_roles_input
            .read(cx)
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let priority = self
            .model_priority_input
            .read(cx)
            .text()
            .trim()
            .parse::<u16>()
            .unwrap_or(80)
            .clamp(1, 100);
        let preferred_agents: Vec<ManagedAgentId> =
            self.runtime.model_draft_agents.iter().copied().collect();
        let enabled = self
            .config
            .models
            .get(&mid)
            .map(|m| m.enabled)
            .unwrap_or(true);

        self.config.models.insert(
            mid.clone(),
            ModelConfig {
                provider: provider_id.clone(),
                display_name,
                roles,
                priority,
                preferred_agents,
                enabled,
            },
        );
        if let Err(e) = self.config.save(&self.paths) {
            self.runtime.modal_error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已保存模型 `{mid}`"),
                UiLocale::EnUs => format!("Saved model `{mid}`"),
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn remove_model_ui(&mut self, model_id: &str, cx: &mut Context<Self>) {
        if self.config.models.remove(model_id).is_some() {
            let _ = self.config.save(&self.paths);
            self.rebuild_local_caches();
            let loc = self.ui_prefs.locale;
            self.show_toast_toned(
                match loc {
                    UiLocale::ZhCn => format!("已移除模型 `{model_id}`"),
                    UiLocale::EnUs => format!("Removed model `{model_id}`"),
                },
                ToastTone::Info,
                cx,
            );
        }
    }

    pub(super) fn open_workflow_editor(
        &mut self,
        editing_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.runtime.modal_error = None;
        if let Some(ref wf_id) = editing_id
            && let Some(wf) = self
                .runtime
                .workflows_catalog
                .iter()
                .find(|w| &w.id == wf_id)
                .cloned()
        {
            self.workflow_id_input
                .update(cx, |i, cx| i.set_text(wf_id, cx));
            self.workflow_name_input
                .update(cx, |i, cx| i.set_text(&wf.name, cx));
            self.workflow_desc_input
                .update(cx, |i, cx| i.set_text(&wf.description, cx));
            let tags_csv = wf.tags.join(", ");
            self.workflow_tags_input
                .update(cx, |i, cx| i.set_text(&tags_csv, cx));
        } else {
            self.workflow_id_input.update(cx, |i, cx| i.clear(cx));
            self.workflow_name_input.update(cx, |i, cx| i.clear(cx));
            self.workflow_desc_input.update(cx, |i, cx| i.clear(cx));
            self.workflow_tags_input.update(cx, |i, cx| i.clear(cx));
        }
        self.active_modal = Some(ActiveModal::WorkflowEditor { editing_id });
        cx.notify();
    }

    pub(super) fn submit_workflow_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let editing_id = match &self.active_modal {
            Some(ActiveModal::WorkflowEditor { editing_id }) => editing_id.clone(),
            _ => return,
        };
        let wf_id = editing_id
            .clone()
            .unwrap_or_else(|| self.workflow_id_input.read(cx).text().trim().to_string());
        if wf_id.is_empty() {
            self.runtime.modal_error = Some(
                loc.tr(
                    "请输入工作流唯一标识（如 my-delivery-flow）",
                    "Please enter a workflow ID",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if let Err(e) = validate_safe_slug(&wf_id) {
            self.runtime.modal_error = Some(e.to_string());
            cx.notify();
            return;
        }
        if editing_id.is_none() && self.runtime.workflows_catalog.iter().any(|w| w.id == wf_id) {
            self.runtime.modal_error = Some(match loc {
                UiLocale::ZhCn => format!("工作流 `{wf_id}` 已存在"),
                UiLocale::EnUs => format!("Workflow `{wf_id}` already exists"),
            });
            cx.notify();
            return;
        }

        let raw_name = self.workflow_name_input.read(cx).text();
        let raw_desc = self.workflow_desc_input.read(cx).text();
        let tags: Vec<String> = self
            .workflow_tags_input
            .read(cx)
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let def = if let Some(ref existing_id) = editing_id
            && let Some(mut existing) = self
                .runtime
                .workflows_catalog
                .iter()
                .find(|w| &w.id == existing_id)
                .cloned()
        {
            existing.name = if raw_name.trim().is_empty() {
                existing.id.clone()
            } else {
                raw_name.trim().to_string()
            };
            existing.description = if raw_desc.trim().is_empty() {
                existing.name.clone()
            } else {
                raw_desc.trim().to_string()
            };
            existing.tags = tags;
            existing
        } else {
            match new_blank_workflow_definition(&wf_id, &raw_name, &raw_desc, tags) {
                Ok(d) => d,
                Err(e) => {
                    self.runtime.modal_error = Some(e.to_string());
                    cx.notify();
                    return;
                }
            }
        };

        if let Err(e) = save_workflow_definition(&self.paths, &def) {
            self.runtime.modal_error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        if let Some(reg_entry) = self.config.workflows.get_mut(&wf_id) {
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

        self.runtime.workflow_sub_mode = WorkflowSubMode::Pipelines;
        self.runtime.selected_workflow = Some(wf_id.clone());
        self.runtime.selected_stage_index = 0;
        self.active_view = PrimaryView::Workflows;
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已保存工作流 `{}` (`/flow-{wf_id}`)", def.name),
                UiLocale::EnUs => format!("Saved workflow `{}` (`/flow-{wf_id}`)", def.name),
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn prompt_import_providers_toml(&mut self, cx: &mut Context<Self>) {
        let prompt_title = self
            .ui_prefs
            .locale
            .tr("选择供应商配置文件 (.toml)", "Select Providers TOML File");
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt_title.into()),
        });
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(chosen) = paths.pop()
            {
                let _ = view.update(cx, |this, cx| {
                    let loc = this.ui_prefs.locale;
                    let raw = match std::fs::read_to_string(&chosen) {
                        Ok(s) => s,
                        Err(e) => {
                            this.show_toast_toned(format!("{e}"), ToastTone::Error, cx);
                            return;
                        }
                    };
                    let bundle = match ProvidersBundleToml::parse_and_validate(&raw) {
                        Ok(b) => b,
                        Err(e) => {
                            this.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
                            return;
                        }
                    };
                    let prov_cnt = bundle.providers.len();
                    let mod_cnt = bundle.models.len();
                    let role_cnt = bundle.routing.roles.len();
                    let first_pid = bundle.providers.keys().next().cloned();
                    for (pid, pcfg) in bundle.providers {
                        this.config.providers.insert(pid, pcfg);
                    }
                    for (mid, mcfg) in bundle.models {
                        this.config.models.insert(mid, mcfg);
                    }
                    for (rid, rcfg) in bundle.routing.roles {
                        this.config.routing.roles.insert(rid, rcfg);
                    }
                    if let Err(e) = this.config.save(&this.paths) {
                        this.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
                        return;
                    }
                    if role_cnt > 0 {
                        let _ = sync_global_routing_policy_skill(&this.paths, &this.config.routing);
                    }
                    if let Some(pid) = first_pid {
                        this.runtime.selected_provider = Some(pid);
                    }
                    this.active_view = PrimaryView::Providers;
                    this.rebuild_local_caches();
                    this.show_toast_toned(
                        match loc {
                            UiLocale::ZhCn => {
                                format!("已导入 {prov_cnt} 个供应商与 {mod_cnt} 款模型")
                            }
                            UiLocale::EnUs => {
                                format!("Imported {prov_cnt} provider(s) and {mod_cnt} model(s)")
                            }
                        },
                        ToastTone::Success,
                        cx,
                    );
                });
            }
        })
        .detach();
    }

    pub(super) fn prompt_export_providers_toml(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        if self.config.providers.is_empty() && self.config.models.is_empty() {
            self.show_toast_toned(
                loc.tr(
                    "当前暂无可导出的供应商或模型配置",
                    "No providers or models to export yet",
                ),
                ToastTone::Info,
                cx,
            );
            return;
        }
        let body = match ProvidersBundleToml::serialize_pretty(
            &self.config.providers,
            &self.config.models,
            &self.config.routing,
        ) {
            Ok(s) => s,
            Err(e) => {
                self.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
                return;
            }
        };
        let rx = cx.prompt_for_new_path(&self.paths.home_dir, Some("preen-providers.toml"));
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(chosen))) = rx.await {
                let dest = if chosen.extension().is_none() {
                    chosen.with_extension("toml")
                } else {
                    chosen
                };
                let _ = view.update(cx, |this, cx| {
                    let loc = this.ui_prefs.locale;
                    match crate::platform::atomic_write_str(&dest, &body) {
                        Ok(()) => {
                            let short = this.paths.shorten_home(&dest);
                            this.show_toast_toned(
                                match loc {
                                    UiLocale::ZhCn => format!("已导出供应商配置至 `{short}`"),
                                    UiLocale::EnUs => format!("Exported providers to `{short}`"),
                                },
                                ToastTone::Success,
                                cx,
                            );
                        }
                        Err(e) => {
                            this.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
                        }
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn prompt_export_workflow_toml(
        &mut self,
        workflow_id: &str,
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
            self.show_toast_toned(
                loc.tr("未找到要导出的工作流", "Workflow not found"),
                ToastTone::Error,
                cx,
            );
            return;
        };
        let suggested = format!("{}.toml", def.id);
        let rx = cx.prompt_for_new_path(&self.paths.home_dir, Some(&suggested));
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(chosen))) = rx.await {
                let _ = view.update(cx, |this, cx| {
                    let loc = this.ui_prefs.locale;
                    match export_workflow_toml_file(&def, &chosen) {
                        Ok(written) => {
                            let short = this.paths.shorten_home(&written);
                            this.show_toast_toned(
                                match loc {
                                    UiLocale::ZhCn => {
                                        format!("已导出工作流 `{}` 至 `{short}`", def.name)
                                    }
                                    UiLocale::EnUs => {
                                        format!("Exported workflow `{}` to `{short}`", def.name)
                                    }
                                },
                                ToastTone::Success,
                                cx,
                            );
                        }
                        Err(e) => {
                            this.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
                        }
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn prompt_import_workflow_toml(&mut self, cx: &mut Context<Self>) {
        let prompt_title = self
            .ui_prefs
            .locale
            .tr("选择工作流定义文件 (.toml)", "Select Workflow TOML File");
        let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt_title.into()),
        });
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await
                && let Some(chosen) = paths.pop()
            {
                let _ = view.update(cx, |this, cx| {
                    let loc = this.ui_prefs.locale;
                    match import_workflow_toml_file(&this.paths, &chosen) {
                        Ok((def, _)) => {
                            let wf_id = def.id.clone();
                            this.active_view = PrimaryView::Workflows;
                            this.runtime.workflow_sub_mode = WorkflowSubMode::Pipelines;
                            this.runtime.selected_workflow = Some(wf_id.clone());
                            this.rebuild_local_caches();
                            this.show_toast_toned(
                                match loc {
                                    UiLocale::ZhCn => {
                                        format!("已导入工作流 `{}` (`{wf_id}`)", def.name)
                                    }
                                    UiLocale::EnUs => {
                                        format!("Imported workflow `{}` (`{wf_id}`)", def.name)
                                    }
                                },
                                ToastTone::Success,
                                cx,
                            );
                        }
                        Err(e) => {
                            this.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
                        }
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn confirm_remove_workflow(
        &mut self,
        workflow_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let retention = self.config.settings.backup_retention;
        match delete_managed_workflow(
            &self.paths,
            workflow_id,
            &mut self.config.workflows,
            &mut self.ledger.managed_workflows,
            retention,
            true,
        ) {
            Ok(()) => {
                let _ = self.ledger.save(&self.paths);
                let _ = self.config.save(&self.paths);
                self.rebuild_local_caches();
                self.runtime.selected_workflow =
                    self.runtime.workflows_catalog.first().map(|w| w.id.clone());
                self.close_modal(window, cx);
                let msg = match self.ui_prefs.locale {
                    UiLocale::ZhCn => format!("已卸载并移除工作流 `{workflow_id}`"),
                    UiLocale::EnUs => format!("Removed workflow `{workflow_id}`"),
                };
                self.show_toast_toned(msg, ToastTone::Info, cx);
            }
            Err(e) => {
                self.close_modal(window, cx);
                self.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
            }
        }
    }

    pub(super) fn open_workflow_stage_editor(
        &mut self,
        workflow_id: String,
        editing_index: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.runtime.modal_error = None;
        let wf_opt = self
            .runtime
            .workflows_catalog
            .iter()
            .find(|w| w.id == workflow_id)
            .cloned();
        let Some(wf) = wf_opt else {
            return;
        };

        if let Some(idx) = editing_index
            && let Some(st) = wf.stages.get(idx)
        {
            self.stage_id_input
                .update(cx, |i, cx| i.set_text(&st.id, cx));
            self.stage_title_input
                .update(cx, |i, cx| i.set_text(&st.title, cx));
            self.stage_role_input.update(cx, |i, cx| {
                i.set_text(st.role.as_deref().unwrap_or(""), cx);
            });
            self.stage_pinned_model_input.update(cx, |i, cx| {
                i.set_text(st.pinned_model.as_deref().unwrap_or(""), cx);
            });
            self.stage_instruction_input
                .update(cx, |i, cx| i.set_text(&st.instruction, cx));
            let in_csv = st.inputs.join(", ");
            self.stage_inputs_input
                .update(cx, |i, cx| i.set_text(&in_csv, cx));
            let out_csv = st.outputs.join(", ");
            self.stage_outputs_input
                .update(cx, |i, cx| i.set_text(&out_csv, cx));
            self.stage_check_cmd_input.update(cx, |i, cx| {
                i.set_text(st.check_command.as_deref().unwrap_or(""), cx);
            });
            self.stage_fail_goto_input.update(cx, |i, cx| {
                i.set_text(st.on_fail_goto.as_deref().unwrap_or(""), cx);
            });
            self.stage_retries_input.update(cx, |i, cx| {
                i.set_text(&st.max_retries.to_string(), cx);
            });
            self.runtime.stage_draft_kind = st.kind;
            self.runtime.stage_draft_pinned_agent = st.pinned_agent;
            self.runtime.stage_draft_worktree = st.worktree_isolation;
        } else {
            let next_num = wf.stages.len() + 1;
            let next_id = format!("step-{next_num}");
            let next_title = format!("Stage {next_num}");
            self.stage_id_input
                .update(cx, |i, cx| i.set_text(&next_id, cx));
            self.stage_title_input
                .update(cx, |i, cx| i.set_text(&next_title, cx));
            self.stage_role_input.update(cx, |i, cx| i.clear(cx));
            self.stage_pinned_model_input
                .update(cx, |i, cx| i.clear(cx));
            self.stage_instruction_input.update(cx, |i, cx| {
                i.set_text("Execute task: {{task}}", cx);
            });
            self.stage_inputs_input.update(cx, |i, cx| i.clear(cx));
            self.stage_outputs_input.update(cx, |i, cx| i.clear(cx));
            self.stage_check_cmd_input.update(cx, |i, cx| i.clear(cx));
            self.stage_fail_goto_input.update(cx, |i, cx| i.clear(cx));
            self.stage_retries_input
                .update(cx, |i, cx| i.set_text("3", cx));
            self.runtime.stage_draft_kind = WorkflowStageKind::Task;
            self.runtime.stage_draft_pinned_agent = None;
            self.runtime.stage_draft_worktree = false;
        }
        self.active_modal = Some(ActiveModal::WorkflowStageEditor {
            workflow_id,
            editing_index,
        });
        cx.notify();
    }

    pub(super) fn submit_workflow_stage_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let (workflow_id, editing_index) = match &self.active_modal {
            Some(ActiveModal::WorkflowStageEditor {
                workflow_id,
                editing_index,
            }) => (workflow_id.clone(), *editing_index),
            _ => return,
        };
        let Some(mut def) = self
            .runtime
            .workflows_catalog
            .iter()
            .find(|w| w.id == workflow_id)
            .cloned()
        else {
            return;
        };

        let st_id = self.stage_id_input.read(cx).text().trim().to_string();
        if st_id.is_empty() {
            self.runtime.modal_error = Some(
                loc.tr("请输入阶段标识 ID（如 step-2）", "Please enter a stage ID")
                    .into(),
            );
            cx.notify();
            return;
        }
        if let Err(e) = validate_safe_slug(&st_id) {
            self.runtime.modal_error = Some(e.to_string());
            cx.notify();
            return;
        }
        let raw_title = self.stage_title_input.read(cx).text();
        let title = if raw_title.trim().is_empty() {
            st_id.clone()
        } else {
            raw_title.trim().to_string()
        };
        let role_raw = self.stage_role_input.read(cx).text();
        let role = (!role_raw.trim().is_empty()).then(|| role_raw.trim().to_string());
        let pmod_raw = self.stage_pinned_model_input.read(cx).text();
        let pinned_model = (!pmod_raw.trim().is_empty()).then(|| pmod_raw.trim().to_string());
        let instruction = self
            .stage_instruction_input
            .read(cx)
            .text()
            .trim()
            .to_string();
        let inputs: Vec<String> = self
            .stage_inputs_input
            .read(cx)
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let outputs: Vec<String> = self
            .stage_outputs_input
            .read(cx)
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let check_raw = self.stage_check_cmd_input.read(cx).text();
        let check_command = (!check_raw.trim().is_empty()).then(|| check_raw.trim().to_string());
        let fail_raw = self.stage_fail_goto_input.read(cx).text();
        let on_fail_goto = (!fail_raw.trim().is_empty()).then(|| fail_raw.trim().to_string());
        let max_retries = self
            .stage_retries_input
            .read(cx)
            .text()
            .trim()
            .parse::<u8>()
            .unwrap_or(3)
            .clamp(1, 20);

        let (
            existing_transitions,
            existing_next_stage,
            existing_host_instruction,
            existing_worker_instruction,
            existing_summary,
        ) = editing_index
            .and_then(|idx| def.stages.get(idx))
            .map(|st| {
                (
                    st.transitions.clone(),
                    st.next_stage.clone(),
                    st.host_instruction.clone(),
                    st.worker_instruction.clone(),
                    st.summary.clone(),
                )
            })
            .unwrap_or_default();

        let new_stage = WorkflowStage {
            id: st_id.clone(),
            title,
            kind: self.runtime.stage_draft_kind,
            role,
            pinned_agent: self.runtime.stage_draft_pinned_agent,
            pinned_model,
            instruction,
            inputs,
            outputs,
            check_command,
            on_fail_goto,
            transitions: existing_transitions,
            next_stage: existing_next_stage,
            max_retries,
            worktree_isolation: self.runtime.stage_draft_worktree,
            host_instruction: existing_host_instruction,
            worker_instruction: existing_worker_instruction,
            summary: existing_summary,
        };

        if let Some(idx) = editing_index
            && idx < def.stages.len()
        {
            def.stages[idx] = new_stage;
        } else {
            def.stages.push(new_stage);
        }

        if let Err(e) = save_workflow_definition(&self.paths, &def) {
            self.runtime.modal_error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        if let Some(reg_entry) = self.config.workflows.get_mut(&workflow_id) {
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
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已保存阶段 `{st_id}`"),
                UiLocale::EnUs => format!("Saved stage `{st_id}`"),
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn open_routing_role_editor(
        &mut self,
        editing_role: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.runtime.modal_error = None;
        if let Some(ref rid) = editing_role
            && let Some(rcfg) = self.config.routing.roles.get(rid).cloned()
        {
            self.role_id_input.update(cx, |i, cx| i.set_text(rid, cx));
            self.role_desc_input
                .update(cx, |i, cx| i.set_text(&rcfg.description, cx));
            let intents_csv = rcfg.match_intents.join(", ");
            self.role_intents_input
                .update(cx, |i, cx| i.set_text(&intents_csv, cx));
        } else {
            self.role_id_input.update(cx, |i, cx| i.clear(cx));
            self.role_desc_input.update(cx, |i, cx| i.clear(cx));
            self.role_intents_input.update(cx, |i, cx| i.clear(cx));
        }
        self.active_modal = Some(ActiveModal::RoutingRoleEditor { editing_role });
        cx.notify();
    }

    pub(super) fn submit_routing_role_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let editing_role = match &self.active_modal {
            Some(ActiveModal::RoutingRoleEditor { editing_role }) => editing_role.clone(),
            _ => return,
        };
        let rid = editing_role
            .clone()
            .unwrap_or_else(|| self.role_id_input.read(cx).text().trim().to_string());
        if rid.is_empty() {
            self.runtime.modal_error = Some(
                loc.tr(
                    "请输入角色标识（如 fast, design, code, review）",
                    "Please enter a role ID",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if let Err(e) = validate_safe_slug(&rid) {
            self.runtime.modal_error = Some(e.to_string());
            cx.notify();
            return;
        }
        if editing_role.is_none() && self.config.routing.roles.contains_key(&rid) {
            self.runtime.modal_error = Some(match loc {
                UiLocale::ZhCn => format!("路由角色 `{rid}` 已存在"),
                UiLocale::EnUs => format!("Routing role `{rid}` already exists"),
            });
            cx.notify();
            return;
        }
        let desc_raw = self.role_desc_input.read(cx).text();
        let description = if desc_raw.trim().is_empty() {
            rid.clone()
        } else {
            desc_raw.trim().to_string()
        };
        let match_intents: Vec<String> = self
            .role_intents_input
            .read(cx)
            .text()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let candidates = self
            .config
            .routing
            .roles
            .get(&rid)
            .map(|r| r.candidates.clone())
            .unwrap_or_default();

        self.config.routing.roles.insert(
            rid.clone(),
            RoutingRoleConfig {
                description,
                match_intents,
                candidates,
            },
        );
        if let Err(e) = self.config.save(&self.paths) {
            self.runtime.modal_error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        let _ = sync_global_routing_policy_skill(&self.paths, &self.config.routing);
        self.active_view = PrimaryView::Workflows;
        self.runtime.workflow_sub_mode = WorkflowSubMode::RoleRouting;
        self.runtime.selected_role = Some(rid.clone());
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已保存路由角色 `{rid}`"),
                UiLocale::EnUs => format!("Saved routing role `{rid}`"),
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn remove_routing_role_ui(&mut self, role_id: &str, cx: &mut Context<Self>) {
        if self.config.routing.roles.remove(role_id).is_some() {
            let _ = self.config.save(&self.paths);
            let _ = sync_global_routing_policy_skill(&self.paths, &self.config.routing);
            self.runtime.selected_role = self.config.routing.roles.keys().next().cloned();
            self.rebuild_local_caches();
            let loc = self.ui_prefs.locale;
            self.show_toast_toned(
                match loc {
                    UiLocale::ZhCn => format!("已移除路由角色 `{role_id}`"),
                    UiLocale::EnUs => format!("Removed routing role `{role_id}`"),
                },
                ToastTone::Info,
                cx,
            );
        }
    }

    pub(super) fn open_role_candidate_editor(&mut self, role_id: String, cx: &mut Context<Self>) {
        self.runtime.modal_error = None;
        self.cand_model_input.update(cx, |i, cx| i.clear(cx));
        self.cand_provider_input.update(cx, |i, cx| i.clear(cx));
        let default_agent = self
            .runtime
            .agent_inventory
            .items
            .iter()
            .find(|i| i.presence == AgentPresence::Installed)
            .map(|i| i.id)
            .unwrap_or(ManagedAgentId::Codex);
        self.runtime.candidate_draft_agent = default_agent;
        self.active_modal = Some(ActiveModal::RoleCandidateEditor { role_id });
        cx.notify();
    }

    pub(super) fn submit_role_candidate_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_prefs.locale;
        let role_id = match &self.active_modal {
            Some(ActiveModal::RoleCandidateEditor { role_id }) => role_id.clone(),
            _ => return,
        };
        let model_raw = self.cand_model_input.read(cx).text();
        let model = (!model_raw.trim().is_empty()).then(|| model_raw.trim().to_string());
        if let Some(ref mid) = model
            && let Err(e) = validate_model_id(mid)
        {
            self.runtime.modal_error = Some(e.to_string());
            cx.notify();
            return;
        }
        let prov_raw = self.cand_provider_input.read(cx).text();
        let provider = (!prov_raw.trim().is_empty()).then(|| prov_raw.trim().to_string());
        if let Some(ref pid) = provider
            && let Err(e) = validate_safe_slug(pid)
        {
            self.runtime.modal_error = Some(e.to_string());
            cx.notify();
            return;
        }
        let agent = self.runtime.candidate_draft_agent;
        if let Some(rcfg) = self.config.routing.roles.get_mut(&role_id) {
            rcfg.candidates.push(RoleCandidateRule {
                agent,
                model,
                provider,
            });
            if let Err(e) = self.config.save(&self.paths) {
                self.runtime.modal_error = Some(format!("{e:#}"));
                cx.notify();
                return;
            }
            let _ = sync_global_routing_policy_skill(&self.paths, &self.config.routing);
        }
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => {
                    format!("已为角色 `{role_id}` 添加候选 `{}`", agent.display_name())
                }
                UiLocale::EnUs => format!(
                    "Added `{}` candidate to role `{role_id}`",
                    agent.display_name()
                ),
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn open_agent_args_editor(
        &mut self,
        agent: Option<ManagedAgentId>,
        cx: &mut Context<Self>,
    ) {
        let target = agent
            .or_else(|| self.config.routing.agent_args.keys().next().copied())
            .or_else(|| {
                self.runtime
                    .agent_inventory
                    .items
                    .iter()
                    .find(|i| i.presence == AgentPresence::Installed)
                    .map(|i| i.id)
            })
            .unwrap_or(ManagedAgentId::Codex);
        self.runtime.modal_error = None;
        let text = format_agent_args_json(
            self.config
                .routing
                .agent_args
                .get(&target)
                .map(|args| args.as_slice()),
        );
        self.agent_args_input
            .update(cx, |i, cx| i.set_text(&text, cx));
        self.active_modal = Some(ActiveModal::AgentArgsEditor { agent: target });
        cx.notify();
    }

    pub(super) fn select_agent_args_target(
        &mut self,
        agent: ManagedAgentId,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.active_modal, Some(ActiveModal::AgentArgsEditor { .. })) {
            return;
        }
        self.runtime.modal_error = None;
        let text = format_agent_args_json(
            self.config
                .routing
                .agent_args
                .get(&agent)
                .map(|args| args.as_slice()),
        );
        self.agent_args_input
            .update(cx, |i, cx| i.set_text(&text, cx));
        self.active_modal = Some(ActiveModal::AgentArgsEditor { agent });
        cx.notify();
    }

    fn persist_agent_args(
        &mut self,
        agent: ManagedAgentId,
        args: Vec<String>,
    ) -> anyhow::Result<()> {
        let previous = self.config.routing.agent_args.get(&agent).cloned();
        self.config.routing.set_agent_args(agent, args)?;
        if let Err(err) = self.config.save(&self.paths) {
            match previous {
                Some(prev) => {
                    self.config.routing.agent_args.insert(agent, prev);
                }
                None => {
                    self.config.routing.agent_args.remove(&agent);
                }
            }
            return Err(err);
        }
        let _ = sync_global_routing_policy_skill(&self.paths, &self.config.routing);
        Ok(())
    }

    pub(super) fn submit_agent_args_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let agent = match &self.active_modal {
            Some(ActiveModal::AgentArgsEditor { agent }) => *agent,
            _ => return,
        };
        let raw = self.agent_args_input.read(cx).text();
        let args = match parse_agent_args_input(&raw) {
            Ok(args) => args,
            Err(err) => {
                self.runtime.modal_error = Some(match loc {
                    UiLocale::ZhCn => {
                        format!("参数格式无效：请输入 JSON 字符串数组（如 [\"--auto\"]）。{err}")
                    }
                    UiLocale::EnUs => {
                        format!(
                            "Invalid launch args: expected a JSON string array (e.g. [\"--auto\"]). {err}"
                        )
                    }
                });
                cx.notify();
                return;
            }
        };
        if let Err(e) = self.persist_agent_args(agent, args) {
            self.runtime.modal_error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!(
                    "已保存 {} 的全局启动参数（跨角色生效）",
                    agent.display_name()
                ),
                UiLocale::EnUs => format!(
                    "Saved global launch args for {} (applies across all roles)",
                    agent.display_name()
                ),
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn clear_agent_args_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let loc = self.ui_prefs.locale;
        let agent = match &self.active_modal {
            Some(ActiveModal::AgentArgsEditor { agent }) => *agent,
            _ => return,
        };
        if let Err(e) = self.persist_agent_args(agent, Vec::new()) {
            self.runtime.modal_error = Some(format!("{e:#}"));
            cx.notify();
            return;
        }
        self.rebuild_local_caches();
        self.close_modal(window, cx);
        self.show_toast_toned(
            match loc {
                UiLocale::ZhCn => format!("已清空 {} 的全局启动参数", agent.display_name()),
                UiLocale::EnUs => {
                    format!("Cleared global launch args for {}", agent.display_name())
                }
            },
            ToastTone::Success,
            cx,
        );
    }

    pub(super) fn install_or_update_builtin_preen_skill_ui(
        &mut self,
        enable_detected: bool,
        cx: &mut Context<Self>,
    ) {
        let was_installed = self.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID);
        let loc = self.ui_prefs.locale;
        match install_or_update_builtin_preen_skill(
            &self.paths,
            &mut self.config,
            &mut self.ledger,
            enable_detected,
        ) {
            Ok((md_path, enabled_agents)) => {
                self.runtime.selected_skill = Some(BUILTIN_PREEN_SKILL_ID.to_string());
                self.runtime.selected_external_skill = None;
                self.rebuild_local_caches();
                let short_path = self.paths.shorten_home(&md_path);
                let msg = match (was_installed, loc) {
                    (false, UiLocale::ZhCn) => format!(
                        "已安装内置 Preen 官方技能（{} · 已挂载 {} 款客户端）",
                        short_path,
                        enabled_agents.len()
                    ),
                    (true, UiLocale::ZhCn) => {
                        format!("已同步更新内置 Preen 官方技能（{short_path}）")
                    }
                    (false, UiLocale::EnUs) => format!(
                        "Installed official Preen Skill ({} · enabled on {} client(s))",
                        short_path,
                        enabled_agents.len()
                    ),
                    (true, UiLocale::EnUs) => {
                        format!("Updated official Preen Skill ({short_path})")
                    }
                };
                self.show_toast_toned(msg, ToastTone::Success, cx);
            }
            Err(e) => {
                self.show_toast_toned(format!("{e:#}"), ToastTone::Error, cx);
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
        let task = cx
            .background_executor()
            .spawn(async move { probe_mcp_server(&sid_bg, &entry, Duration::from_secs(8)) });

        cx.spawn(async move |view, cx| {
            let report = task.await;
            let _ = view.update(cx, |this, cx| {
                this.runtime.probing_mcp = None;
                let ok = report.ok;
                let summary_msg = if ok {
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
                this.show_toast_toned(
                    summary_msg,
                    if ok {
                        ToastTone::Success
                    } else {
                        ToastTone::Error
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    pub(super) fn trigger_probe_all_mcps(&mut self, cx: &mut Context<Self>) {
        if self.runtime.probing_all_mcps.is_some() || self.config.mcp_servers.is_empty() {
            return;
        }
        let queue: Vec<(String, McpServerEntry)> = self
            .config
            .mcp_servers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let total = queue.len();
        self.runtime.probing_all_mcps = Some(ProbeAllProgress {
            completed: 0,
            total,
            current_server: queue.first().map(|(id, _)| id.clone()),
        });
        cx.notify();

        let paths_bg = self.paths.clone();
        cx.spawn(async move |view, cx| {
            let reports = cx
                .background_executor()
                .spawn(async move {
                    crate::core::mcp_probe::probe_mcp_servers_concurrent(
                        &paths_bg,
                        &queue,
                        Duration::from_secs(8),
                    )
                })
                .await;
            let healthy = reports.iter().filter(|r| r.ok).count();
            let _ = view.update(cx, |this, cx| {
                for rep in reports {
                    this.runtime
                        .probe_reports
                        .insert(rep.server_id.clone(), rep);
                }
                this.runtime.probing_all_mcps = None;
                let loc = this.ui_prefs.locale;
                let msg = match loc {
                    UiLocale::ZhCn => format!("全部自检完成：{healthy}/{total} 项 MCP 服务健康"),
                    UiLocale::EnUs => {
                        format!("Probe all complete: {healthy}/{total} MCP servers healthy")
                    }
                };
                this.show_toast_toned(
                    msg,
                    if healthy == total {
                        ToastTone::Success
                    } else {
                        ToastTone::Warning
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    fn navigate_active_list(&mut self, delta: isize, cx: &mut Context<Self>) {
        match self.active_view {
            PrimaryView::Skills => {
                let items = self.filtered_catalog_skills(cx);
                if items.is_empty() {
                    return;
                }
                let cur = items
                    .iter()
                    .position(|i| {
                        (i.is_managed && self.runtime.selected_skill.as_deref() == Some(&i.id))
                            || (!i.is_managed
                                && self.runtime.selected_external_skill.as_deref() == Some(&i.id))
                    })
                    .unwrap_or(0);
                let next = (cur as isize + delta).rem_euclid(items.len() as isize) as usize;
                let chosen = &items[next];
                if chosen.is_managed {
                    self.runtime.selected_skill = Some(chosen.id.clone());
                    self.runtime.selected_external_skill = None;
                } else {
                    self.runtime.selected_external_skill = Some(chosen.id.clone());
                    self.runtime.selected_skill = None;
                }
                self.runtime.expand_skill_md = false;
                cx.notify();
            }
            PrimaryView::Mcp => {
                let items = self.filtered_mcp_servers(cx);
                if items.is_empty() {
                    return;
                }
                let cur = items
                    .iter()
                    .position(|(id, _)| self.runtime.selected_mcp.as_deref() == Some(id.as_str()))
                    .unwrap_or(0);
                let next = (cur as isize + delta).rem_euclid(items.len() as isize) as usize;
                self.runtime.selected_mcp = Some(items[next].0.clone());
                self.runtime.mcp_expand_tools = false;
                cx.notify();
            }
            PrimaryView::Agents => {
                let items = self.filtered_agent_inventory(cx);
                if items.is_empty() {
                    return;
                }
                let cur = items
                    .iter()
                    .position(|i| self.runtime.selected_managed_agent == Some(i.id))
                    .unwrap_or(0);
                let next = (cur as isize + delta).rem_euclid(items.len() as isize) as usize;
                self.runtime.selected_managed_agent = Some(items[next].id);
                cx.notify();
            }
            PrimaryView::Providers => {
                let items = self.filtered_providers(cx);
                if items.is_empty() {
                    return;
                }
                let cur = items
                    .iter()
                    .position(|(id, _)| {
                        self.runtime.selected_provider.as_deref() == Some(id.as_str())
                    })
                    .unwrap_or(0);
                let next = (cur as isize + delta).rem_euclid(items.len() as isize) as usize;
                self.runtime.selected_provider = Some(items[next].0.clone());
                cx.notify();
            }
            PrimaryView::Workflows => {
                match self.runtime.workflow_sub_mode {
                    WorkflowSubMode::Pipelines => {
                        let items = self.filtered_workflows(cx);
                        if items.is_empty() {
                            return;
                        }
                        let cur = items
                            .iter()
                            .position(|w| {
                                self.runtime.selected_workflow.as_deref() == Some(w.id.as_str())
                            })
                            .unwrap_or(0);
                        let next = (cur as isize + delta).rem_euclid(items.len() as isize) as usize;
                        self.runtime.selected_workflow = Some(items[next].id.clone());
                    }
                    WorkflowSubMode::RoleRouting => {
                        let items = self.filtered_routing_roles(cx);
                        if items.is_empty() {
                            return;
                        }
                        let cur = items
                            .iter()
                            .position(|(id, _)| {
                                self.runtime.selected_role.as_deref() == Some(id.as_str())
                            })
                            .unwrap_or(0);
                        let next = (cur as isize + delta).rem_euclid(items.len() as isize) as usize;
                        self.runtime.selected_role = Some(items[next].0.clone());
                    }
                }
                cx.notify();
            }
            PrimaryView::Overview => {}
        }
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
        let skill_cnt = self.runtime.skill_catalog_snapshot.skills.len();
        let mcp_cnt = self.config.mcp_servers.len();
        let agent_cnt = self.runtime.agent_inventory.installed_count;
        let pending = self.runtime.scan_report.pending_attention_count();
        let now_utc = chrono::Utc::now();
        let prov_total = self.config.providers.len();
        let prov_attention = self
            .config
            .providers
            .keys()
            .filter(|id| {
                self.runtime
                    .quota_ledger
                    .providers
                    .get(*id)
                    .is_some_and(|st| {
                        st.is_on_cooldown(now_utc)
                            || matches!(
                                st.level,
                                QuotaHealthLevel::Low | QuotaHealthLevel::Exhausted
                            )
                    })
            })
            .count();
        let prov_badge = if prov_total == 0 {
            None
        } else if prov_attention > 0 {
            Some((
                format!("{}/{prov_total}", prov_total.saturating_sub(prov_attention)),
                NavBadgeTone::Amber,
            ))
        } else {
            Some((prov_total.to_string(), NavBadgeTone::Accent))
        };
        let wf_cnt = self.runtime.workflows_catalog.len();
        let managed_skill_cnt = self.config.skills.len();

        let nav_items: Vec<AnyElement> = [
            (
                PrimaryView::Overview,
                IconName::Home,
                (pending > 0).then(|| (pending.to_string(), NavBadgeTone::Amber)),
            ),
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
            (
                PrimaryView::Agents,
                IconName::Terminal,
                (agent_cnt > 0).then(|| (agent_cnt.to_string(), NavBadgeTone::Accent)),
            ),
            (PrimaryView::Providers, IconName::Activity, prov_badge),
            (
                PrimaryView::Workflows,
                IconName::Flow,
                (wf_cnt > 0).then(|| (wf_cnt.to_string(), NavBadgeTone::Accent)),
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
                cx.listener(move |this, _, window, cx| {
                    this.active_view = v;
                    window.focus(&this.root_focus, cx);
                    cx.notify();
                }),
            )
        })
        .collect();

        let status_dot_color = if managed_skill_cnt > 0 {
            p.success_bright
        } else {
            p.subtle_text
        };

        let footer_status = match (loc, skill_cnt > managed_skill_cnt) {
            (UiLocale::ZhCn, true) => format!("{managed_skill_cnt}/{skill_cnt} 项 Skills"),
            (UiLocale::ZhCn, false) => format!("{managed_skill_cnt} 项 Skills"),
            (UiLocale::EnUs, true) => format!("{managed_skill_cnt}/{skill_cnt} Skills"),
            (UiLocale::EnUs, false) => format!("{managed_skill_cnt} Skills"),
        };
        let settings_tip: &'static str = if cfg!(target_os = "macos") {
            loc.tr("软件设置 (⌘,)", "Settings (⌘,)")
        } else {
            loc.tr("软件设置 (Ctrl+,)", "Settings (Ctrl+,)")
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
                                img(ImageSource::Resource(Resource::Embedded(
                                    APP_ICON_PATH.into(),
                                )))
                                .w(ui_length(32.0))
                                .h(ui_length(32.0))
                                .flex_none(),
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
                                            .child(
                                                loc.tr("本地 AI 资产与编排", "AI Assets & Routing"),
                                            ),
                                    ),
                            ),
                    )
                    .child(div().w_full().px(ui_length(10.0)).pt(ui_length(4.0)).child(
                        sidebar_nav_track(
                            p,
                            "preen-primary-nav-track",
                            self.active_view.index(),
                            nav_items,
                        ),
                    )),
            )
            .child(
                div()
                    .w_full()
                    .p(ui_length(10.0))
                    .border_t_1()
                    .border_color(p.border_subtle.to_hsla())
                    .child(sidebar_footer_bar(
                        p,
                        (
                            "preen-sidebar-agent-status",
                            usize::from(self.active_modal.is_some()),
                        ),
                        status_dot_color,
                        footer_status,
                        self.active_modal.is_none().then(|| {
                            loc.tr(
                                "点击重新扫描技能与客户端配置",
                                "Click to rescan Skills & client configs",
                            )
                        }),
                        Some(std::rc::Rc::new(cx.listener(|this, _, _, cx| {
                            this.refresh_host_scan_async(true, cx);
                        }))),
                        (
                            "preen-sidebar-settings-gear",
                            usize::from(self.active_modal.is_some()),
                        ),
                        settings_tip,
                        cx.listener(|this, _, window, cx| {
                            this.active_modal = Some(ActiveModal::Settings);
                            window.focus(&this.root_focus, cx);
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
        let mod_p = mod_shortcut_prefix();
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
                let consolidatable_cnt = self
                    .runtime
                    .skill_catalog_snapshot
                    .skills
                    .iter()
                    .filter(|s| {
                        s.is_managed
                            && matches!(
                                s.attribution,
                                crate::core::skill_catalog::SkillAttribution::ManagedLocalExternal { .. }
                                    | crate::core::skill_catalog::SkillAttribution::ManagedExternal { .. }
                            )
                    })
                    .count();
                if consolidatable_cnt > 0 {
                    let lbl = match loc {
                        UiLocale::ZhCn => format!("全部迁入标准目录 ({consolidatable_cnt})"),
                        UiLocale::EnUs => format!("Move All to Store ({consolidatable_cnt})"),
                    };
                    actions.push(
                        button_with_spinner(
                            "topbar-consolidate-all-skills-btn",
                            p,
                            lbl,
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Download),
                            self.runtime.syncing_background,
                            false,
                            self.runtime.syncing_background,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.consolidate_all_skills_to_store_ui(cx);
                            }),
                        )
                        .into_any_element(),
                    );
                }
                if !self.config.skills.contains_key(BUILTIN_PREEN_SKILL_ID) {
                    actions.push(
                        button(
                            "topbar-install-preen-skill-btn",
                            p,
                            loc.tr("安装 Preen Skill", "Install Preen Skill"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Download),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.install_or_update_builtin_preen_skill_ui(true, cx);
                            }),
                        )
                        .into_any_element(),
                    );
                }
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
                            this.open_mcp_editor(None, false, cx);
                        }),
                    )
                    .into_any_element(),
                );
            }
            PrimaryView::Agents => {
                actions.push(
                    button(
                        "topbar-rescan-agents-btn",
                        p,
                        loc.tr("重新扫描", "Rescan"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Refresh),
                        false,
                        self.runtime.agents_scanning,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.rescan_agent_inventory_async(true, cx);
                        }),
                    )
                    .into_any_element(),
                );
            }
            PrimaryView::Providers => {
                actions.push(
                    button(
                        "topbar-import-providers-btn",
                        p,
                        loc.tr("导入", "Import"),
                        ButtonVariant::Outline,
                        ButtonSize::Small,
                        Some(IconName::Download),
                        false,
                        false,
                        None,
                        cx.listener(|this, _, _, cx| {
                            this.prompt_import_providers_toml(cx);
                        }),
                    )
                    .into_any_element(),
                );
                if !self.config.providers.is_empty() {
                    actions.push(
                        button(
                            "topbar-export-providers-btn",
                            p,
                            loc.tr("导出", "Export"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Follow),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.prompt_export_providers_toml(cx);
                            }),
                        )
                        .into_any_element(),
                    );
                }
                actions.push(
                    button(
                        "topbar-add-provider-btn",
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
                    )
                    .into_any_element(),
                );
            }
            PrimaryView::Workflows => match self.runtime.workflow_sub_mode {
                WorkflowSubMode::Pipelines => {
                    actions.push(
                        button(
                            "topbar-import-workflow-btn",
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
                        )
                        .into_any_element(),
                    );
                    if let Some(sel_wf_id) = self
                        .runtime
                        .selected_workflow
                        .clone()
                        .filter(|sel| self.runtime.workflows_catalog.iter().any(|w| &w.id == sel))
                        .or_else(|| self.runtime.workflows_catalog.first().map(|w| w.id.clone()))
                    {
                        actions.push(
                            button(
                                "topbar-export-workflow-btn",
                                p,
                                loc.tr("导出", "Export"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Follow),
                                false,
                                false,
                                None,
                                cx.listener(move |this, _, _, cx| {
                                    this.prompt_export_workflow_toml(&sel_wf_id, cx);
                                }),
                            )
                            .into_any_element(),
                        );
                    }
                    actions.push(
                        button(
                            "topbar-add-workflow-btn",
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
                    );
                }
                WorkflowSubMode::RoleRouting => {
                    actions.push(
                        button(
                            "topbar-import-roles-btn",
                            p,
                            loc.tr("导入", "Import"),
                            ButtonVariant::Outline,
                            ButtonSize::Small,
                            Some(IconName::Download),
                            false,
                            false,
                            None,
                            cx.listener(|this, _, _, cx| {
                                this.prompt_import_providers_toml(cx);
                            }),
                        )
                        .into_any_element(),
                    );
                    if !self.config.routing.roles.is_empty() || !self.config.providers.is_empty() {
                        actions.push(
                            button(
                                "topbar-export-roles-btn",
                                p,
                                loc.tr("导出", "Export"),
                                ButtonVariant::Outline,
                                ButtonSize::Small,
                                Some(IconName::Follow),
                                false,
                                false,
                                None,
                                cx.listener(|this, _, _, cx| {
                                    this.prompt_export_providers_toml(cx);
                                }),
                            )
                            .into_any_element(),
                        );
                    }
                    actions.push(
                        button(
                            "topbar-add-role-btn",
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
                    );
                }
            },
        }

        let cmd_tip = match loc {
            UiLocale::ZhCn => format!("快捷命令面板 ({mod_p}K)"),
            UiLocale::EnUs => format!("Command Palette ({mod_p}K)"),
        };
        let modal_closed = self.active_modal.is_none();
        let (srch_shortcut, use_cmd_clover) = if cfg!(target_os = "macos") {
            (Some("K"), true)
        } else {
            (Some("Ctrl+K"), false)
        };
        actions.push(
            topbar_search_trigger(
                "topbar-command-palette",
                p,
                loc.tr("搜索…", "Search…"),
                srch_shortcut,
                use_cmd_clover,
                modal_closed.then(|| cmd_tip.into()),
                cx.listener(|this, _, window, cx| {
                    this.open_command_palette(window, cx);
                }),
            )
            .into_any_element(),
        );

        let lang_tip = loc.fmt_topbar_lang_tooltip(mod_p);
        actions.push(
            topbar_badge_button(
                "topbar-toggle-locale",
                p,
                loc.topbar_badge(),
                modal_closed.then(|| lang_tip.into()),
                cx.listener(|this, _, _, cx| {
                    let next = this.ui_prefs.locale.toggle();
                    this.apply_locale(next, cx);
                }),
            )
            .into_any_element(),
        );

        let is_dark = self.ui_prefs.theme.is_dark();
        let theme_tip = match loc {
            UiLocale::ZhCn => format!("切换深浅色主题 ({mod_p}D)"),
            UiLocale::EnUs => format!("Toggle Dark / Light ({mod_p}D)"),
        };
        let theme_icon = if is_dark {
            IconName::Sun
        } else {
            IconName::Moon
        };
        actions.push(
            topbar_icon_button(
                "topbar-toggle-theme",
                p,
                theme_icon,
                modal_closed.then(|| theme_tip.into()),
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
                cx.listener(|this, _, win, cx| {
                    this.request_window_close(win, cx);
                }),
            )
        });

        unified_topbar(
            p,
            self.active_view.title_localized(loc),
            actions,
            csd_controls,
        )
    }
}

impl Render for PreenAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.set_rem_size(px(BASE_REM_SIZE * self.ui_prefs.zoom_factor()));
        let layout = crate::gui::shell::Viewport::from_window(window);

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
        if toast_state.as_ref().is_some_and(|(_, _, _, anim)| *anim) {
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
            Color::TRANSPARENT
        } else {
            p.background
        };

        let main_canvas = match self.active_view {
            PrimaryView::Overview => self
                .render_overview_view(layout, &p, glow_time, pulse, cx)
                .into_any_element(),
            PrimaryView::Skills => self.render_skills_view(layout, &p, cx).into_any_element(),
            PrimaryView::Mcp => self.render_mcp_view(layout, &p, cx).into_any_element(),
            PrimaryView::Agents => self.render_agents_view(layout, &p, cx).into_any_element(),
            PrimaryView::Providers => self
                .render_providers_view(layout, &p, cx)
                .into_any_element(),
            PrimaryView::Workflows => self
                .render_workflows_view(layout, &p, cx)
                .into_any_element(),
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
                            layout,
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
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_hidden()
                        .relative()
                        .top(ui_length(view_offset_y))
                        .opacity(view_alpha)
                        .flex()
                        .flex_col()
                        .child(main_canvas),
                ),
        )
        .when_some(modal_layer, |el, overlay| el.child(overlay))
        .child(self.render_close_prompt(&p, inner_corners, cx))
        .when_some(toast_state, |el, (msg, tone, alpha, _)| {
            el.child(render_toned_toast(&p, &msg, tone, alpha))
        });

        track_focus_visibility(
            div()
                .size_full()
                .relative()
                .track_focus(&self.root_focus)
                .on_action(cx.listener(|this, _: &SwitchOverview, window, cx| {
                    this.active_view = PrimaryView::Overview;
                    window.focus(&this.root_focus, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SwitchSkills, window, cx| {
                    this.active_view = PrimaryView::Skills;
                    window.focus(&this.root_focus, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SwitchMcp, window, cx| {
                    this.active_view = PrimaryView::Mcp;
                    window.focus(&this.root_focus, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SwitchAgents, window, cx| {
                    this.active_view = PrimaryView::Agents;
                    window.focus(&this.root_focus, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SwitchProviders, window, cx| {
                    this.active_view = PrimaryView::Providers;
                    window.focus(&this.root_focus, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SwitchWorkflows, window, cx| {
                    this.active_view = PrimaryView::Workflows;
                    window.focus(&this.root_focus, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &ToggleCommandPalette, window, cx| {
                    if this.active_modal == Some(ActiveModal::CommandPalette) {
                        this.close_modal(window, cx);
                    } else {
                        this.open_command_palette(window, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &ToggleSettings, window, cx| {
                    if this.active_modal == Some(ActiveModal::Settings) {
                        this.close_modal(window, cx);
                    } else {
                        this.active_modal = Some(ActiveModal::Settings);
                        window.focus(&this.root_focus, cx);
                        cx.notify();
                    }
                }))
                .on_action(cx.listener(|this, _: &ToggleThemeMode, _, cx| {
                    let next = this.ui_prefs.theme.toggled_mode_pair();
                    this.apply_theme(next, cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleLocaleMode, _, cx| {
                    let next = this.ui_prefs.locale.toggle();
                    this.apply_locale(next, cx);
                }))
                .on_action(cx.listener(|this, _: &RescanAll, _, cx| {
                    this.refresh_host_scan_async(true, cx);
                }))
                .on_action(cx.listener(|this, _: &OpenAutoConfigure, window, cx| {
                    this.open_sync_preview_modal(false, cx);
                    window.focus(&this.root_focus, cx);
                }))
                .on_action(
                    cx.listener(|this, _: &QuickAddAsset, _, cx| match this.active_view {
                        PrimaryView::Skills => this.open_skill_create_modal(cx),
                        PrimaryView::Mcp => this.open_mcp_editor(None, false, cx),
                        PrimaryView::Agents => this.rescan_agent_inventory_async(true, cx),
                        PrimaryView::Providers => this.open_provider_editor(None, cx),
                        PrimaryView::Workflows => match this.runtime.workflow_sub_mode {
                            WorkflowSubMode::Pipelines => this.open_workflow_editor(None, cx),
                            WorkflowSubMode::RoleRouting => this.open_routing_role_editor(None, cx),
                        },
                        PrimaryView::Overview => this.open_sync_preview_modal(false, cx),
                    }),
                )
                .on_action(cx.listener(|this, _: &QuitApp, window, cx| {
                    this.quit_desktop(window, cx);
                }))
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    let key = ev.keystroke.key.as_str();
                    let mods = ev.keystroke.modifiers;

                    // Layered Esc dismiss: ClosePrompt -> ActiveModal -> Clear Search
                    if key == "escape" {
                        if this.has_visible_close_prompt() {
                            this.cancel_close_prompt(window, cx);
                            cx.stop_propagation();
                            return;
                        }
                        if this.active_modal.is_some() {
                            if !this.runtime.submitting_git_import
                                && !this.runtime.syncing_background
                            {
                                this.close_modal(window, cx);
                            }
                            cx.stop_propagation();
                            return;
                        }
                        if this.active_view == PrimaryView::Skills
                            && !this.skill_search_input.read(cx).text().is_empty()
                        {
                            this.skill_search_input.update(cx, |i, cx| i.clear(cx));
                            window.focus(&this.root_focus, cx);
                            cx.notify();
                            return;
                        }
                        if this.active_view == PrimaryView::Mcp
                            && !this.mcp_search_input.read(cx).text().is_empty()
                        {
                            this.mcp_search_input.update(cx, |i, cx| i.clear(cx));
                            window.focus(&this.root_focus, cx);
                            cx.notify();
                            return;
                        }
                        if this.active_view == PrimaryView::Agents
                            && !this.agent_search_input.read(cx).text().is_empty()
                        {
                            this.agent_search_input.update(cx, |i, cx| i.clear(cx));
                            window.focus(&this.root_focus, cx);
                            cx.notify();
                            return;
                        }
                        if this.active_view == PrimaryView::Providers
                            && !this.provider_search_input.read(cx).text().is_empty()
                        {
                            this.provider_search_input.update(cx, |i, cx| i.clear(cx));
                            window.focus(&this.root_focus, cx);
                            cx.notify();
                            return;
                        }
                        if this.active_view == PrimaryView::Workflows
                            && !this.workflow_search_input.read(cx).text().is_empty()
                        {
                            this.workflow_search_input.update(cx, |i, cx| i.clear(cx));
                            window.focus(&this.root_focus, cx);
                            cx.notify();
                            return;
                        }
                    }

                    // Arrow navigation inside Command Palette (works even while search input is focused)
                    if this.active_modal == Some(ActiveModal::CommandPalette) {
                        let count = this.collect_command_palette_entries(cx).len();
                        if key == "up" {
                            this.runtime.command_palette.move_up(count);
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        if key == "down" {
                            this.runtime.command_palette.move_down(count);
                            cx.stop_propagation();
                            cx.notify();
                            return;
                        }
                        return;
                    }

                    // Master list ↑ / ↓ navigation when no modal or search input is focused
                    if (key == "up" || key == "down")
                        && this.active_modal.is_none()
                        && !this.has_visible_close_prompt()
                        && !mods.control
                        && !mods.platform
                        && !mods.alt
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
                        let agent_focused = this
                            .agent_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let prov_focused = this
                            .provider_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let wf_focused = this
                            .workflow_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        if !skill_focused
                            && !mcp_focused
                            && !agent_focused
                            && !prov_focused
                            && !wf_focused
                        {
                            this.navigate_active_list(if key == "up" { -1 } else { 1 }, cx);
                            cx.stop_propagation();
                            return;
                        }
                    }

                    // `/` focuses search on Skills/MCP/Agents or opens Command Palette on Overview
                    if key == "/"
                        && !mods.control
                        && !mods.platform
                        && !mods.alt
                        && this.active_modal.is_none()
                        && !this.has_visible_close_prompt()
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
                        let agent_focused = this
                            .agent_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let prov_focused = this
                            .provider_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        let wf_focused = this
                            .workflow_search_input
                            .read(cx)
                            .focus_handle(cx)
                            .is_focused(window);
                        if !skill_focused
                            && !mcp_focused
                            && !agent_focused
                            && !prov_focused
                            && !wf_focused
                        {
                            match this.active_view {
                                PrimaryView::Skills => {
                                    this.skill_search_input
                                        .update(cx, |i, cx| i.focus(window, cx));
                                    cx.stop_propagation();
                                }
                                PrimaryView::Mcp => {
                                    this.mcp_search_input
                                        .update(cx, |i, cx| i.focus(window, cx));
                                    cx.stop_propagation();
                                }
                                PrimaryView::Agents => {
                                    this.agent_search_input
                                        .update(cx, |i, cx| i.focus(window, cx));
                                    cx.stop_propagation();
                                }
                                PrimaryView::Providers => {
                                    this.provider_search_input
                                        .update(cx, |i, cx| i.focus(window, cx));
                                    cx.stop_propagation();
                                }
                                PrimaryView::Workflows => {
                                    this.workflow_search_input
                                        .update(cx, |i, cx| i.focus(window, cx));
                                    cx.stop_propagation();
                                }
                                PrimaryView::Overview => {
                                    this.open_command_palette(window, cx);
                                    cx.stop_propagation();
                                }
                            }
                        }
                    }
                }))
                .child(framed)
                .children(window_resize_handles(window)),
        )
    }
}

/// Top floating semantic toast matching `perch_ui::components::toast_overlay` geometry & contrast,
/// tinted with a 2% status dot corresponding to `ToastTone`.
fn render_toned_toast(
    p: &ThemePalette,
    message: &str,
    tone: ToastTone,
    alpha: f32,
) -> impl IntoElement {
    let alpha = alpha.clamp(0.0, 1.0);
    let light_toast_bg = Color::hex(0x1f282e).mix(p.accent, 0.10);
    let light_toast_border = Color::hex(0x324049).mix(p.accent, 0.18);
    let toast_bg = p.theme_color(light_toast_bg, p.elevated);
    let toast_border = p.theme_color(light_toast_border, p.border_strong);
    let toast_fg = Color::hex(0xf2f7f8);
    let dot_c = match tone {
        ToastTone::Info => p.accent,
        ToastTone::Success => p.success_bright,
        ToastTone::Warning => p.warning,
        ToastTone::Error => p.danger,
    };

    div()
        .absolute()
        .top(ui_length(52.0 - (1.0 - alpha) * 8.0))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .opacity(alpha)
        .child(
            div()
                .max_w(ui_length(540.0))
                .px(ui_length(14.0))
                .py(ui_length(9.0))
                .gap(ui_length(9.0))
                .rounded(ui_length(10.0))
                .bg(toast_bg)
                .border_1()
                .border_color(toast_border.to_hsla())
                .shadow_lg()
                .flex()
                .items_center()
                .child(
                    div()
                        .w(ui_length(7.0))
                        .h(ui_length(7.0))
                        .flex_none()
                        .rounded_full()
                        .bg(dot_c),
                )
                .child(
                    div()
                        .text_size(ui_length(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(toast_fg.to_hsla())
                        .child(message.to_string()),
                ),
        )
}

pub(super) fn collect_agent_latest_backups(paths: &PreenPaths) -> BTreeMap<AgentId, BackupInfo> {
    let mut map = BTreeMap::new();
    for agent in AgentId::ALL {
        if let Some(info) = adapter_for(agent).latest_backup(paths) {
            map.insert(agent, info);
        }
    }
    map
}

/// Equal-width horizontal segmented pill item that places `.flex_1().min_w_0()` and
/// `.flex().items_center().justify_center()` directly on the same clickable element, ensuring
/// labels stay dead-center inside narrow side-rail filter bars without nested block percentage drift.
#[allow(clippy::too_many_arguments)]
pub(super) fn centered_segmented_pill_item(
    p: &ThemePalette,
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    active: bool,
    px_pad: f32,
    py_pad: f32,
    font_size: f32,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let el_id: gpui::ElementId = id.into();
    let anim_id = (el_id.clone(), "preen-pill-item-t");
    let hover_bg = p.theme_color(
        Color::hex_alpha(0x09090b, 0.04),
        Color::hex_alpha(0xffffff, 0.045),
    );
    let press_bg = p.theme_color(
        Color::hex_alpha(0x09090b, 0.075),
        Color::hex_alpha(0xffffff, 0.085),
    );
    let muted_fg = p.muted;
    let active_fg = p.text;
    let label: gpui::SharedString = label.into();
    let on_click = std::rc::Rc::new(on_click);

    animated_bool(
        anim_id,
        active,
        DURATION_FAST,
        ease_out_cubic,
        move |item_t| {
            let text_color = palette_color(item_t, muted_fg, active_fg);
            let on_click = std::rc::Rc::clone(&on_click);
            let label = label.clone();
            let el_id = el_id.clone();

            div()
                .id(el_id)
                .flex_1()
                .min_w_0()
                .px(ui_length(px_pad))
                .py(ui_length(py_pad))
                .rounded(ui_length(7.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| if active { s } else { s.bg(hover_bg) })
                .active(move |s| s.bg(press_bg))
                .on_click(move |ev, win, cx| on_click(ev, win, cx))
                .child(
                    div()
                        .text_size(ui_length(font_size))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(text_color.to_hsla())
                        .whitespace_nowrap()
                        .child(label),
                )
                .into_any_element()
        },
    )
    .into_any_element()
}

/// Truncates a single-line summary string cleanly with an ellipsis (`…`) using width-weighted
/// units (`ASCII = 1`, `CJK/wide = 2`) and preferring ASCII word boundaries so GPUI 0.2.2's
/// unshaped FreeType width estimation never clips the trailing `…` at the right edge of narrow
/// master-list rails.
pub(super) fn ellipsize_single_line(text: &str, max_units: usize) -> String {
    let cleaned: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_weight = |c: char| -> usize { if c.is_ascii() { 1 } else { 2 } };
    let total_units: usize = cleaned.chars().map(char_weight).sum();
    if total_units <= max_units || max_units <= 2 {
        return cleaned;
    }

    let budget = max_units.saturating_sub(1);
    let mut used = 0usize;
    let mut cut_byte = 0usize;
    let mut last_space_byte = None;
    for (idx, ch) in cleaned.char_indices() {
        let w = char_weight(ch);
        if used + w > budget {
            break;
        }
        used += w;
        cut_byte = idx + ch.len_utf8();
        if ch == ' ' {
            last_space_byte = Some(idx);
        }
    }

    // Prefer clean ASCII word boundary if it doesn't discard too much of the line
    let chosen_end = match last_space_byte {
        Some(sp) if sp * 3 >= cut_byte * 2 && cleaned[..cut_byte].is_ascii() => sp,
        _ => cut_byte,
    };
    let prefix = cleaned[..chosen_end].trim_end_matches([' ', ',', ';', ':', '-', '+', '&', '/']);
    format!("{prefix}…")
}

fn format_agent_args_json(args: Option<&[String]>) -> String {
    args.and_then(|items| serde_json::to_string(items).ok())
        .unwrap_or_else(|| "[]".to_string())
}

fn parse_agent_args_input(raw: &str) -> Result<Vec<String>, serde_json::Error> {
    serde_json::from_str::<Vec<String>>(raw.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_args_json_input_formats_and_validates_string_arrays() {
        assert_eq!(format_agent_args_json(None), "[]");
        assert_eq!(format_agent_args_json(Some(&[])), "[]");
        let args = vec!["--auto".to_string(), "a b".to_string()];
        let encoded = format_agent_args_json(Some(&args));
        assert!(!encoded.contains('\n'));
        assert_eq!(parse_agent_args_input(&encoded).unwrap(), args);

        assert_eq!(
            parse_agent_args_input("  []  ").unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            parse_agent_args_input(r#"["--flag", "value with spaces"]"#).unwrap(),
            vec!["--flag".to_string(), "value with spaces".to_string()]
        );
        for invalid in [
            "",
            "--auto",
            "\"--auto\"",
            "{}",
            "[\"--auto\", 1]",
            "[true]",
            "[",
        ] {
            assert!(
                parse_agent_args_input(invalid).is_err(),
                "should reject: {invalid}"
            );
        }
    }

    #[test]
    fn ellipsize_single_line_keeps_short_text_and_breaks_cleanly() {
        assert_eq!(ellipsize_single_line("Short summary", 36), "Short summary");
        let en = ellipsize_single_line("Ergonomic desktop interaction & contrast audit rules", 36);
        assert!(en.ends_with('…'));
        assert!(en.chars().count() <= 36);
        assert!(!en.ends_with("&…"));

        let zh = ellipsize_single_line("集中管理主流通用技能目录与全部已检出客户端的多端挂载", 36);
        assert!(zh.ends_with('…'));
        assert!(
            zh.chars()
                .map(|c| if c.is_ascii() { 1 } else { 2 })
                .sum::<usize>()
                <= 37
        );

        let mixed = ellipsize_single_line("阶段 A\n完成  spec_doc 设计\n并输出需求文档", 24);
        assert!(!mixed.contains('\n'));
        assert!(!mixed.contains("  "));
        assert!(mixed.ends_with('…'));
        assert!(
            mixed
                .chars()
                .map(|c| if c.is_ascii() { 1 } else { 2 })
                .sum::<usize>()
                <= 25
        );

        let model = ellipsize_single_line(
            "claude-3-7-sonnet-20250219-thinking-extended-context-window-preview",
            32,
        );
        assert!(model.ends_with('…'));
        assert!(model.chars().count() <= 32);
        assert!(
            model
                .chars()
                .map(|c| if c.is_ascii() { 1 } else { 2 })
                .sum::<usize>()
                <= 33
        );
    }
}

mod workbench;
