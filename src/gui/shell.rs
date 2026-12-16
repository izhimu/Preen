//! Safe (`#![forbid(unsafe_code)]`) cross-platform frameless window shell delegating directly to
//! `perch_ui::shell` for compositor-verified backdrop blur and native/CSD window chrome policies.

use std::sync::atomic::{AtomicU8, Ordering};

use gpui::{Bounds, Pixels, WindowBounds, WindowKind, WindowOptions, px, size};
pub use perch_ui::shell::{
    MACOS_TRAFFIC_LIGHT_CLEARANCE_X, SIDEBAR_WIDTH, UNIFIED_HEADER_HEIGHT, WINDOW_CORNER_RADIUS,
    handle_csd_titlebar_mouse_down, macos_traffic_light_inset_active, platform_titlebar_options,
    platform_window_background, uses_custom_window_controls,
};

pub const APP_ID: &str = "dev.preen.desktop";
pub const BLUR_ENV_VAR: &str = "PREEN_WINDOW_BLUR";

pub const MIN_WINDOW_WIDTH: f32 = 820.0;
pub const MIN_WINDOW_HEIGHT: f32 = 560.0;

/// Cached compositor probe (`0` = unprobed, `1` = unsupported, `2` = supported).
static BLUR_SUPPORT_CACHE: AtomicU8 = AtomicU8::new(0);

pub fn compositor_supports_window_blur() -> bool {
    match BLUR_SUPPORT_CACHE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => refresh_compositor_window_blur_support(),
    }
}

pub fn refresh_compositor_window_blur_support() -> bool {
    let supported =
        perch_ui::shell::detect_compositor_window_blur_support(APP_ID, Some(BLUR_ENV_VAR));
    BLUR_SUPPORT_CACHE.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
    supported
}

pub fn build_window_options(bounds: Bounds<Pixels>, blur_enabled: bool) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(platform_titlebar_options(
            "Preen",
            cfg!(target_os = "macos"),
            perch_ui::shell::MACOS_TRAFFIC_LIGHT_POS,
        )),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_movable: true,
        is_resizable: true,
        is_minimizable: true,
        display_id: None,
        app_id: Some(APP_ID.to_string()),
        window_background: platform_window_background(cfg!(target_os = "linux"), blur_enabled),
        window_min_size: Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT))),
        #[cfg(target_os = "linux")]
        window_decorations: Some(gpui::WindowDecorations::Client),
        #[cfg(not(target_os = "linux"))]
        window_decorations: None,
        tabbing_identifier: None,
    }
}
