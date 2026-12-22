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

pub(crate) const SETTINGS_MODAL_BASE_SIZE: (f32, f32) = (920., 640.);
pub(crate) const SETTINGS_MODAL_MAX_SIZE: (f32, f32) = (1280., 860.);

pub(crate) fn responsive_grid_columns(
    available_width: f32,
    min_col_width: f32,
    gap: f32,
    min_cols: usize,
    max_cols: usize,
) -> usize {
    let min = min_cols.max(1);
    if available_width <= 0. || min_col_width <= 0. {
        return min;
    }
    (((available_width + gap) / (min_col_width + gap)).floor() as usize)
        .clamp(min, max_cols.max(min))
}

pub(crate) fn responsive_pane_width(
    logical_vw: f32,
    base_w: f32,
    max_w: f32,
    start_vw: f32,
    full_vw: f32,
) -> f32 {
    if logical_vw <= start_vw {
        return base_w;
    }
    let t = ((logical_vw - start_vw) / (full_vw - start_vw)).clamp(0., 1.);
    (base_w + (max_w - base_w) * t).round()
}

pub(crate) fn responsive_canvas_padding(
    logical_vw: f32,
    base_px: f32,
    wide_px: f32,
    breakpoint_vw: f32,
) -> f32 {
    if logical_vw >= breakpoint_vw {
        wide_px
    } else {
        base_px
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn responsive_modal_size(
    logical_vw: f32,
    logical_vh: f32,
    base_w: f32,
    base_h: f32,
    ratio_w: f32,
    ratio_h: f32,
    max_w: f32,
    max_h: f32,
    margin: f32,
) -> (f32, f32) {
    let avail_w = (logical_vw - 2. * margin).max(320.);
    let avail_h = (logical_vh - 2. * margin).max(280.);
    (
        (logical_vw * ratio_w)
            .max(base_w)
            .min(max_w)
            .min(avail_w)
            .round(),
        (logical_vh * ratio_h)
            .max(base_h)
            .min(max_h)
            .min(avail_h)
            .round(),
    )
}

pub(crate) fn empty_slots(cols: usize, len: usize) -> usize {
    (cols - len % cols) % cols
}

fn matrix_cols(width: f32) -> usize {
    responsive_grid_columns(width, 280., 10., 1, 4)
}

/// Viewport in logical units used by ui_length.
#[derive(Clone, Copy)]
pub(crate) struct Viewport {
    w: f32,
    h: f32,
}
impl Viewport {
    pub(crate) fn from_window(window: &gpui::Window) -> Self {
        let size = window.viewport_size();
        Self::logical(
            size.width.into(),
            size.height.into(),
            window.rem_size().into(),
        )
    }
    pub(crate) fn logical(width: f32, height: f32, rem: f32) -> Self {
        let scale = (rem / perch_ui::theme::BASE_REM_SIZE).max(0.5);
        Self {
            w: width / scale,
            h: height / scale,
        }
    }
    pub(crate) fn settings_size(self) -> (f32, f32) {
        let (bw, bh) = SETTINGS_MODAL_BASE_SIZE;
        let (mw, mh) = SETTINGS_MODAL_MAX_SIZE;
        responsive_modal_size(self.w, self.h, bw, bh, 0.76, 0.80, mw, mh, 20.)
    }
    pub(crate) fn theme_columns(self) -> usize {
        responsive_grid_columns(self.settings_size().0 - 206. - 48., 270., 10., 1, 3)
    }
    pub(crate) fn canvas_padding(self) -> f32 {
        responsive_canvas_padding(self.w, 24., 32., 1600.)
    }

    fn main_width(self) -> f32 {
        (self.w - SIDEBAR_WIDTH).max(320.)
    }
    fn overview_width(self) -> f32 {
        self.main_width() - 2. * self.canvas_padding()
    }
    pub(crate) fn overview_columns(self, count: usize) -> usize {
        responsive_grid_columns(self.overview_width(), 410., 14., 1, 4).min(count.max(1))
    }
    pub(crate) fn rail_width(self) -> f32 {
        responsive_pane_width(self.w, 286., 360., 1280., 2200.)
    }
    pub(crate) fn detail_padding(self) -> f32 {
        // Recover the usual gutter as soon as two 280px tiles and their gap fit.
        if (1120.0..1144.0).contains(&self.w) {
            return 10. + (self.w - 1120.) / 2.;
        }
        22. + ((self.w - 1600.) / 60.).clamp(0., 10.)
    }
    fn detail_width(self) -> f32 {
        self.main_width() - self.rail_width() - 2. * self.detail_padding()
    }
    pub(crate) fn matrix_columns(self) -> usize {
        matrix_cols((self.detail_width() - 36.).max(260.))
    }
    pub(crate) fn batch_size(self) -> (f32, f32) {
        responsive_modal_size(self.w, self.h, 860., 620., 0.72, 0.80, 1200., 840., 20.)
    }
}

#[cfg(test)]
mod fullscreen_layout {
    use super::*;
    const WIDTHS: [f32; 6] = [820., 1060., 1120., 1280., 1920., 2560.];
    const SMALL: [Viewport; 2] = [Viewport { w: 820., h: 560. }, Viewport { w: 960., h: 640. }];
    fn layout(w: f32) -> Viewport {
        Viewport { w, h: 1080. }
    }
    fn fits(v: Viewport, (w, h): (f32, f32)) {
        assert!(w <= v.w - 40. && h <= v.h - 40.);
    }
    #[test]
    fn viewport_scale() {
        for w in WIDTHS {
            for scale in [0.8, 1., 1.25, 1.5] {
                let v = Viewport::logical(w * scale, 1080. * scale, 16. * scale);
                assert_eq!((v.w, v.h), (w, 1080.));
                assert_eq!(v.theme_columns(), layout(w).theme_columns());
            }
        }
        for (rem, w) in [(4., 3840.), (20., 1536.), (24., 1280.)] {
            assert_eq!(Viewport::logical(1920., 1080., rem).w, w);
        }
    }
    #[test]
    fn settings_sizes() {
        for v in SMALL {
            fits(v, v.settings_size());
        }
        for (w, h, size, n) in [
            (820., 560., (780., 520.), 1),
            (1060., 680., (920., 640.), 2),
            (1400., 900., (1064., 720.), 2),
            (1920., 1080., (1280., 860.), 3),
        ] {
            let v = Viewport { w, h };
            assert_eq!(v.settings_size(), size);
            assert_eq!(v.theme_columns(), n);
        }
    }

    #[test]
    fn overview_columns() {
        for (w, n) in WIDTHS.into_iter().zip([1, 1, 2, 2, 3, 4]) {
            assert_eq!(layout(w).overview_columns(10), n);
        }
        assert_eq!(layout(1920.).overview_width(), 1648.);
        assert_eq!(layout(1920.).overview_columns(0), 1);
        assert_eq!(empty_slots(3, 2), 1);
    }
    #[test]
    fn detail_width() {
        for (w, p) in [(1120., 10.), (1144., 22.)] {
            assert_eq!(layout(w).detail_padding(), p);
        }
        for (w, n) in [(1280., 286.), (1920., 337.), (2200., 360.)] {
            assert_eq!(layout(w).rail_width(), n);
        }
        assert!(layout(1920.).detail_width() >= 1320.);
    }
    #[test]
    fn matrix_columns() {
        for (w, n) in WIDTHS.into_iter().zip([1, 1, 2, 2, 4, 4]) {
            assert_eq!(layout(w).matrix_columns(), n);
        }
        assert_eq!(matrix_cols(569.), 1);
        assert_eq!(matrix_cols(570.), 2);
        assert_eq!(empty_slots(4, 5), 3);
    }
    #[test]
    fn batch_modal() {
        assert_eq!(layout(1920.).batch_size(), (1200., 840.));
        for v in SMALL {
            fits(v, v.batch_size());
        }
    }
}
