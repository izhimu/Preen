//! GPUI desktop entry point for Preen (`#[cfg(feature = "gui")]`).

pub mod shell;
pub mod state;
pub mod theme;
pub mod views;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::Result;
use gpui::{App, AppContext, Application, Bounds, px, size};
use perch_ui::{PerchAssets, motion::set_reduced};

use crate::{
    core::registry::{OwnershipLedger, PreenConfig},
    gui::{
        shell::{build_window_options, compositor_supports_window_blur},
        state::UiPreferences,
        views::{PreenAppView, bind_preen_keys},
    },
    platform::{PreenPaths, SingleInstanceGuard},
};

pub fn run_desktop() -> Result<()> {
    let paths = PreenPaths::resolve()?;
    paths.ensure_base_dirs()?;

    let wake_flag = Arc::new(AtomicBool::new(false));
    let Some(_instance_guard) =
        SingleInstanceGuard::acquire_or_wake(&paths.data_dir, Arc::clone(&wake_flag))?
    else {
        return Ok(());
    };

    let config = PreenConfig::load_or_default(&paths)?;
    let ledger = OwnershipLedger::load_or_default(&paths)?;
    let ui_prefs = UiPreferences::load_or_default(&paths);

    Application::new()
        .with_assets(PerchAssets::new())
        .run(move |cx: &mut App| {
            bind_preen_keys(cx, ui_prefs.theme);
            if ui_prefs.reduce_motion {
                set_reduced(cx, true);
            }

            let blur_enabled = ui_prefs.window_blur && compositor_supports_window_blur();
            let bounds = Bounds::centered(
                None,
                size(
                    px(ui_prefs.window_width as f32),
                    px(ui_prefs.window_height as f32),
                ),
                cx,
            );
            let options = build_window_options(bounds, blur_enabled);

            if cx
                .open_window(options, move |window, cx| {
                    cx.new(|cx| PreenAppView::new(paths, config, ledger, ui_prefs, window, cx))
                })
                .is_err()
            {
                cx.quit();
                return;
            }

            // Poll single-instance wakeup requests so invoking `preen` again raises the active window
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(120))
                        .await;
                    let keep_running = cx
                        .update(|cx| {
                            if cx.windows().is_empty() {
                                cx.quit();
                                return false;
                            }
                            if wake_flag.swap(false, Ordering::SeqCst) {
                                cx.activate(true);
                            }
                            true
                        })
                        .unwrap_or(false);
                    if !keep_running {
                        break;
                    }
                }
            })
            .detach();
        });

    Ok(())
}
