//! GPUI desktop entry point for Preen (`#[cfg(feature = "gui")]`): single-instance activation,
//! resident cross-platform system tray, hide-to-tray window resumption, and hidden-state
//! quick auto-sync / fingerprint drift refresh.

pub mod assets;
pub mod shell;
pub mod state;
pub mod theme;
pub mod tray;
pub mod views;

use std::{
    cell::RefCell,
    rc::Rc,
    sync::mpsc::{self, Sender},
    time::{Duration, Instant},
};

use anyhow::Result;
use gpui::{App, AppContext, Bounds, WindowBounds, px, size};
use perch_ui::motion::set_reduced;

use crate::{
    adapters::compute_host_fingerprint_with_extra_dirs,
    core::{
        apply::{auto_configure_or_sync_all, scan_host_agents},
        model::AgentId,
        registry::{OwnershipLedger, PreenConfig},
    },
    gui::{
        shell::{
            build_window_options_with_bounds, compositor_supports_window_blur,
            ensure_windows_window_visible,
        },
        state::UiPreferences,
        tray::{DesktopCommand, DesktopCommandHub, MainThreadTray, TrayController, TraySnapshot},
        views::{
            PreenAppView, bind_preen_keys,
            window_tray::{AppWindowLaunchArgs, WindowResume},
        },
    },
    platform::{PreenPaths, SingleInstanceGuard},
};

const HIDDEN_DRIFT_CHECK_INTERVAL: Duration = Duration::from_secs(12);

pub fn run_desktop() -> Result<()> {
    let paths = PreenPaths::resolve()?;
    paths.ensure_base_dirs()?;

    #[cfg(target_os = "linux")]
    crate::platform::desktop_entry::ensure_linux_desktop_integration();

    let command_hub = DesktopCommandHub::default();
    let Some(_instance_guard) =
        SingleInstanceGuard::acquire(&paths.data_dir, command_hub.wake_callback())?
    else {
        return Ok(());
    };

    let ui_prefs = UiPreferences::load_or_default(&paths);
    let (initial_snapshot, initial_fp) =
        build_tray_snapshot(&paths, !ui_prefs.start_minimized_to_tray, None);

    run_desktop_session(
        paths,
        command_hub,
        initial_snapshot,
        initial_fp,
        ui_prefs.start_minimized_to_tray,
    );
    Ok(())
}

fn open_preen_window(
    cx: &mut App,
    paths: PreenPaths,
    hidden_tx: Sender<WindowResume>,
    resume: Option<WindowResume>,
    command_hub: DesktopCommandHub,
    tray_controller: TrayController,
) {
    command_hub.reset_window_closed();
    let ui_prefs = UiPreferences::load_or_default(&paths);
    bind_preen_keys(cx, ui_prefs.theme);
    set_reduced(cx, ui_prefs.reduce_motion);

    let blur_enabled = ui_prefs.window_blur && compositor_supports_window_blur();
    let bounds = resume
        .as_ref()
        .map(|saved| saved.bounds)
        .unwrap_or_else(|| {
            WindowBounds::Windowed(Bounds::centered(
                None,
                size(
                    px(ui_prefs.window_width as f32),
                    px(ui_prefs.window_height as f32),
                ),
                cx,
            ))
        });
    let options = build_window_options_with_bounds(bounds, blur_enabled);
    let launch_args = AppWindowLaunchArgs {
        paths,
        hidden_window: hidden_tx,
        tray_controller: tray_controller.clone(),
        command_hub,
        resume,
    };

    tray_controller.set_window_visible(true);
    let opening = cx.open_window(options, move |window, cx| {
        ensure_windows_window_visible(window);
        window.activate_window();
        cx.new(|cx| PreenAppView::new(launch_args, window, cx))
    });
    cx.activate(true);
    cx.spawn(async move |cx| {
        if let Err(error) = opening.await {
            eprintln!("Failed to open Preen desktop window: {error:#}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

fn compute_current_fingerprint(paths: &PreenPaths) -> u64 {
    let config = PreenConfig::load_or_default(paths).unwrap_or_default();
    let extra_dirs = config.enabled_skill_source_paths(paths);
    compute_host_fingerprint_with_extra_dirs(paths, &extra_dirs)
}

fn build_tray_snapshot(
    paths: &PreenPaths,
    window_visible: bool,
    update_available: Option<String>,
) -> (TraySnapshot, u64) {
    let ui_prefs = UiPreferences::load_or_default(paths);
    let mut config = PreenConfig::load_or_default(paths).unwrap_or_default();
    let mut ledger = OwnershipLedger::load_or_default(paths).unwrap_or_default();
    let report = scan_host_agents(paths, &mut config, &mut ledger, None).ok();

    let detected_agents = report
        .as_ref()
        .map(|r| r.agents.iter().filter(|a| a.detected).count())
        .unwrap_or(0);
    let pending_attention = report
        .as_ref()
        .map(|r| r.pending_attention_count())
        .unwrap_or(0);

    let extra_dirs = config.enabled_skill_source_paths(paths);
    let fingerprint = compute_host_fingerprint_with_extra_dirs(paths, &extra_dirs);

    let snapshot = TraySnapshot {
        locale: ui_prefs.locale,
        window_visible,
        detected_agents,
        total_agents: AgentId::ALL.len(),
        managed_skills: config.skills.len(),
        managed_mcps: config.mcp_servers.len(),
        pending_attention,
        update_available,
    };
    (snapshot, fingerprint)
}

fn refresh_tray_snapshot_headless(
    paths: &PreenPaths,
    tray_controller: &TrayController,
    window_visible: bool,
) -> u64 {
    let update_available = tray_controller.snapshot().update_available;
    let (snapshot, fp) = build_tray_snapshot(paths, window_visible, update_available);
    tray_controller.update_snapshot(snapshot);
    fp
}

fn run_headless_quick_auto_sync(paths: &PreenPaths, tray_controller: &TrayController) -> u64 {
    let _ = crate::core::registry::with_locked_registry_and_ledger(paths, |config, ledger| {
        auto_configure_or_sync_all(paths, config, ledger)
    });
    refresh_tray_snapshot_headless(paths, tray_controller, false)
}

#[cfg(target_os = "macos")]
fn run_desktop_session(
    paths: PreenPaths,
    command_hub: DesktopCommandHub,
    initial_snapshot: TraySnapshot,
    initial_fp: u64,
    start_minimized: bool,
) {
    let main_tray = Rc::new(RefCell::new(Some(MainThreadTray::new(
        command_hub.clone(),
        initial_snapshot,
    ))));
    let tray_controller = main_tray
        .borrow()
        .as_ref()
        .expect("tray owner initialized")
        .controller();
    let (hidden_tx, hidden_rx) = mpsc::channel::<WindowResume>();
    let latest_resume: Rc<RefCell<Option<WindowResume>>> = Rc::new(RefCell::new(None));

    let hub_for_reopen = command_hub.clone();
    let gpui_app = gpui_platform::application().with_assets(assets::preen_assets());
    gpui_app.on_reopen(move |_cx| {
        hub_for_reopen.request_show();
    });

    let tray_for_run = Rc::clone(&main_tray);
    let ctrl_for_run = tray_controller.clone();
    let hub_for_run = command_hub.clone();
    let tx_for_run = hidden_tx.clone();
    let resume_store = Rc::clone(&latest_resume);

    gpui_app.run(move |cx: &mut App| {
        // Initialize NSStatusBar inside `applicationDidFinishLaunching:` so GPUI's `GPUIApplication`
        // subclass is already installed as `NSApp`.
        if let Some(ref mut tray_owner) = *tray_for_run.borrow_mut() {
            tray_owner.ensure_initialized_on_ui_thread();
        }

        if start_minimized && ctrl_for_run.is_available() {
            ctrl_for_run.set_window_visible(false);
        } else {
            open_preen_window(
                cx,
                paths.clone(),
                tx_for_run.clone(),
                None,
                hub_for_run.clone(),
                ctrl_for_run.clone(),
            );
        }

        let tray_for_bg = Rc::clone(&tray_for_run);
        let paths_bg = paths.clone();
        cx.spawn(async move |cx| {
            let mut last_drift_check = Instant::now();
            let mut last_fp = initial_fp;

            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                while let Ok(saved) = hidden_rx.try_recv() {
                    *resume_store.borrow_mut() = Some(saved);
                }

                let is_hidden = cx.update(|cx| {
                    if let Some(ref mut tray_owner) = *tray_for_bg.borrow_mut() {
                        tray_owner.sync_if_needed();
                    }
                    cx.windows().is_empty()
                });

                if !is_hidden {
                    last_drift_check = Instant::now();
                    continue;
                }

                // Periodically check zero-parsing host mtime fingerprint while hidden.
                if last_drift_check.elapsed() >= HIDDEN_DRIFT_CHECK_INTERVAL {
                    last_drift_check = Instant::now();
                    let p_probe = paths_bg.clone();
                    let ctrl_probe = ctrl_for_run.clone();
                    let prev_fp = last_fp;
                    last_fp = cx
                        .background_executor()
                        .spawn(async move {
                            let fp = compute_current_fingerprint(&p_probe);
                            if fp != prev_fp {
                                refresh_tray_snapshot_headless(&p_probe, &ctrl_probe, false)
                            } else {
                                prev_fp
                            }
                        })
                        .await;
                }

                let next_cmd = hub_for_run.take_command();
                match next_cmd {
                    Some(DesktopCommand::Quit) => {
                        cx.update(|cx| {
                            let _ = tray_for_bg.borrow_mut().take();
                            cx.quit();
                        });
                        break;
                    }
                    Some(DesktopCommand::RescanHost) => {
                        let p_scan = paths_bg.clone();
                        let ctrl_scan = ctrl_for_run.clone();
                        last_fp = cx
                            .background_executor()
                            .spawn(async move {
                                refresh_tray_snapshot_headless(&p_scan, &ctrl_scan, false)
                            })
                            .await;
                        last_drift_check = Instant::now();
                    }
                    Some(DesktopCommand::QuickAutoSync) => {
                        let p_sync = paths_bg.clone();
                        let ctrl_sync = ctrl_for_run.clone();
                        last_fp = cx
                            .background_executor()
                            .spawn(async move { run_headless_quick_auto_sync(&p_sync, &ctrl_sync) })
                            .await;
                        last_drift_check = Instant::now();
                    }
                    Some(DesktopCommand::ShowOrFocus) => {
                        cx.update(|cx| {
                            let resume = resume_store.borrow_mut().take();
                            open_preen_window(
                                cx,
                                paths_bg.clone(),
                                tx_for_run.clone(),
                                resume,
                                hub_for_run.clone(),
                                ctrl_for_run.clone(),
                            );
                        });
                    }
                    Some(DesktopCommand::OpenView(target)) => {
                        cx.update(|cx| {
                            let mut resume = resume_store.borrow_mut().take();
                            if let Some(ref mut saved) = resume {
                                saved.active_view = target.into();
                            } else {
                                hub_for_run.send(DesktopCommand::OpenView(target));
                            }
                            open_preen_window(
                                cx,
                                paths_bg.clone(),
                                tx_for_run.clone(),
                                resume,
                                hub_for_run.clone(),
                                ctrl_for_run.clone(),
                            );
                        });
                    }
                    Some(DesktopCommand::OpenSettings) => {
                        cx.update(|cx| {
                            let resume = resume_store.borrow_mut().take();
                            hub_for_run.send(DesktopCommand::OpenSettings);
                            open_preen_window(
                                cx,
                                paths_bg.clone(),
                                tx_for_run.clone(),
                                resume,
                                hub_for_run.clone(),
                                ctrl_for_run.clone(),
                            );
                        });
                    }
                    Some(DesktopCommand::HideToTray) | None => {}
                }
            }
        })
        .detach();
    });
}

#[cfg(not(target_os = "macos"))]
fn run_desktop_session(
    paths: PreenPaths,
    command_hub: DesktopCommandHub,
    initial_snapshot: TraySnapshot,
    mut last_fp: u64,
    start_minimized: bool,
) {
    let main_tray = Rc::new(RefCell::new(MainThreadTray::new(
        command_hub.clone(),
        initial_snapshot,
    )));
    let tray_controller = main_tray.borrow().controller();
    let (hidden_tx, hidden_rx) = mpsc::channel::<WindowResume>();
    let mut resume: Option<WindowResume> = None;

    // Handle `start_minimized_to_tray`: wait briefly for Linux D-Bus SNI or initialize Windows
    // STA tray before deciding whether to enter the hidden tray loop directly.
    let start_in_tray = if start_minimized {
        #[cfg(target_os = "linux")]
        {
            let deadline = Instant::now() + Duration::from_millis(450);
            while !tray_controller.is_available() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if tray_controller.is_available() {
                tray_controller.set_window_visible(false);
                true
            } else {
                false
            }
        }
        #[cfg(windows)]
        {
            let tray_init = Rc::clone(&main_tray);
            let ctrl_init = tray_controller.clone();
            let started_hidden = Rc::new(RefCell::new(false));
            let started_hidden_flag = Rc::clone(&started_hidden);
            gpui_platform::application()
                .with_assets(assets::preen_assets())
                .run(move |cx: &mut App| {
                    tray_init.borrow_mut().ensure_initialized_on_ui_thread();
                    if ctrl_init.is_available() {
                        ctrl_init.set_window_visible(false);
                        *started_hidden_flag.borrow_mut() = true;
                    }
                    cx.quit();
                });
            let hidden = *started_hidden.borrow();
            hidden
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            false
        }
    } else {
        false
    };

    let mut skip_first_window_open = start_in_tray;

    loop {
        if !skip_first_window_open {
            let tray_for_run = Rc::clone(&main_tray);
            let ctrl_for_run = tray_controller.clone();
            let hub_for_run = command_hub.clone();
            let tx_for_run = hidden_tx.clone();
            let paths_for_run = paths.clone();
            let next_resume = resume.take();

            gpui_platform::application()
                .with_assets(assets::preen_assets())
                .run(move |cx: &mut App| {
                    tray_for_run.borrow_mut().ensure_initialized_on_ui_thread();
                    open_preen_window(
                        cx,
                        paths_for_run,
                        tx_for_run,
                        next_resume,
                        hub_for_run,
                        ctrl_for_run,
                    );
                    // Keep Windows native tray icon/tooltip/menu synchronized on the main thread
                    // while the GPUI window is open.
                    #[cfg(not(target_os = "linux"))]
                    {
                        let tray_sync = Rc::clone(&tray_for_run);
                        cx.spawn(async move |cx| {
                            loop {
                                cx.background_executor()
                                    .timer(Duration::from_millis(250))
                                    .await;
                                let keep = cx.update(|cx| {
                                    tray_sync.borrow_mut().sync_if_needed();
                                    !cx.windows().is_empty()
                                });
                                if !keep {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                });
        }

        let mut latest_hidden: Option<WindowResume> = None;
        while let Ok(saved) = hidden_rx.try_recv() {
            latest_hidden = Some(saved);
        }

        if !skip_first_window_open && latest_hidden.is_none() {
            // Normal explicit quit (no `WindowResume` emitted by hide-to-tray).
            break;
        }
        skip_first_window_open = false;

        if command_hub.is_quit_pending() {
            break;
        }

        tray_controller.set_window_visible(false);
        main_tray.borrow_mut().sync_if_needed();

        let mut last_drift_check = Instant::now();
        let should_reopen = loop {
            tray::pump_windows_tray_messages();
            main_tray.borrow_mut().sync_if_needed();

            if last_drift_check.elapsed() >= HIDDEN_DRIFT_CHECK_INTERVAL {
                last_drift_check = Instant::now();
                let fp = compute_current_fingerprint(&paths);
                if fp != last_fp {
                    last_fp = refresh_tray_snapshot_headless(&paths, &tray_controller, false);
                    main_tray.borrow_mut().sync_if_needed();
                }
            }

            let wait_slice = if cfg!(windows) {
                Duration::from_millis(50)
            } else {
                Duration::from_millis(250)
            };
            match command_hub.wait_timeout_while_hidden(wait_slice) {
                Some(DesktopCommand::Quit) => break false,
                Some(DesktopCommand::ShowOrFocus) => break true,
                Some(DesktopCommand::OpenView(target)) => {
                    if let Some(ref mut saved) = latest_hidden {
                        saved.active_view = target.into();
                    } else {
                        command_hub.send(DesktopCommand::OpenView(target));
                    }
                    break true;
                }
                Some(DesktopCommand::OpenSettings) => {
                    command_hub.send(DesktopCommand::OpenSettings);
                    break true;
                }
                Some(DesktopCommand::RescanHost) => {
                    last_fp = refresh_tray_snapshot_headless(&paths, &tray_controller, false);
                    last_drift_check = Instant::now();
                    main_tray.borrow_mut().sync_if_needed();
                }
                Some(DesktopCommand::QuickAutoSync) => {
                    last_fp = run_headless_quick_auto_sync(&paths, &tray_controller);
                    last_drift_check = Instant::now();
                    main_tray.borrow_mut().sync_if_needed();
                }
                Some(DesktopCommand::HideToTray) | None => {}
            }
        };

        if should_reopen {
            resume = latest_hidden;
        } else {
            break;
        }
    }
}
