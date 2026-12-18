//! Cross-platform frameless window shell delegating directly to `perch_ui::shell` for
//! compositor-verified backdrop blur and native/CSD window chrome policies, plus tray window
//! bounds restoration and Windows visibility guard.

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

/// Builds standard windowed `WindowOptions` from centered/persisted `Bounds<Pixels>`.
pub fn build_window_options(bounds: Bounds<Pixels>, blur_enabled: bool) -> WindowOptions {
    build_window_options_with_bounds(WindowBounds::Windowed(bounds), blur_enabled)
}

/// Builds `WindowOptions` accepting an explicit `WindowBounds` (Windowed, Maximized, or
/// Fullscreen), allowing seamless geometry restoration across hide-to-tray cycles.
pub fn build_window_options_with_bounds(
    window_bounds: WindowBounds,
    blur_enabled: bool,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(window_bounds),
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
        ..Default::default()
    }
}

/// Ensures a newly created or tray-restored Win32 window is visible (`ShowWindow(SW_SHOWNORMAL)`),
/// working around Windows launch/reopen cases where GPUI creates a hidden top-level HWND.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub fn ensure_windows_window_visible(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    const SW_SHOWNORMAL: i32 = 1;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn IsWindowVisible(hwnd: *mut core::ffi::c_void) -> i32;
        fn ShowWindow(hwnd: *mut core::ffi::c_void, n_cmd_show: i32) -> i32;
    }

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = win32.hwnd.get() as *mut core::ffi::c_void;
    // SAFETY: `hwnd` is a live Win32 window owned by GPUI on the UI thread for the duration of
    // this call; `IsWindowVisible` and `ShowWindow` are standard non-owning User32 queries.
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
    }
}

/// No-op on non-Windows platforms where GPUI shows windows directly on creation.
#[cfg(not(target_os = "windows"))]
pub fn ensure_windows_window_visible(_window: &gpui::Window) {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

    #[test]
    fn window_options_preserve_explicit_window_bounds_and_app_id() {
        let rect = Bounds::new(point(px(40.0), px(50.0)), size(px(1200.0), px(780.0)));
        let opts_windowed = build_window_options(rect, false);
        assert_eq!(opts_windowed.app_id.as_deref(), Some(APP_ID));
        assert!(matches!(
            opts_windowed.window_bounds,
            Some(WindowBounds::Windowed(_))
        ));
        assert_eq!(
            opts_windowed.window_min_size,
            Some(size(px(MIN_WINDOW_WIDTH), px(MIN_WINDOW_HEIGHT)))
        );

        let opts_max = build_window_options_with_bounds(WindowBounds::Maximized(rect), true);
        assert!(matches!(
            opts_max.window_bounds,
            Some(WindowBounds::Maximized(_))
        ));
    }
}
