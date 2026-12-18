//! Resident cross-platform system tray for Preen (`Linux` StatusNotifierItem via pure D-Bus
//! `ksni`; `Windows` `Shell_NotifyIconW` and `macOS` `NSStatusBar` via `tray-icon`), paired with
//! a zero-idle-wakeup `Condvar`-backed `DesktopCommandHub`.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Condvar, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use image::{ImageFormat, imageops::FilterType};

use crate::gui::{
    assets::APP_ICON_PNG,
    shell::APP_ID,
    state::{PrimaryView, UiLocale},
};

#[cfg(target_os = "linux")]
const APP_NAME: &str = "Preen";

#[cfg(not(target_os = "linux"))]
const MENU_ID_STATUS: &str = "preen-tray-status";
#[cfg(not(target_os = "linux"))]
const MENU_ID_STATUS_PENDING: &str = "preen-tray-status-pending";
#[cfg(not(target_os = "linux"))]
const MENU_ID_SHOW: &str = "preen-tray-show";
#[cfg(not(target_os = "linux"))]
const MENU_ID_HIDE: &str = "preen-tray-hide";
#[cfg(not(target_os = "linux"))]
const MENU_ID_AUTO_SYNC: &str = "preen-tray-auto-sync";
#[cfg(not(target_os = "linux"))]
const MENU_ID_RESCAN: &str = "preen-tray-rescan";
#[cfg(not(target_os = "linux"))]
const MENU_ID_UPDATE: &str = "preen-tray-update";
#[cfg(not(target_os = "linux"))]
const MENU_ID_SETTINGS: &str = "preen-tray-settings";
#[cfg(not(target_os = "linux"))]
const MENU_ID_QUIT: &str = "preen-tray-quit";

/// Primary view target reachable directly from the system tray context menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TrayViewTarget {
    Overview,
    Skills,
    Mcp,
    Agents,
    Providers,
    Workflows,
}

impl From<TrayViewTarget> for PrimaryView {
    fn from(value: TrayViewTarget) -> Self {
        match value {
            TrayViewTarget::Overview => Self::Overview,
            TrayViewTarget::Skills => Self::Skills,
            TrayViewTarget::Mcp => Self::Mcp,
            TrayViewTarget::Agents => Self::Agents,
            TrayViewTarget::Providers => Self::Providers,
            TrayViewTarget::Workflows => Self::Workflows,
        }
    }
}

impl From<PrimaryView> for TrayViewTarget {
    fn from(value: PrimaryView) -> Self {
        match value {
            PrimaryView::Overview => Self::Overview,
            PrimaryView::Skills => Self::Skills,
            PrimaryView::Mcp => Self::Mcp,
            PrimaryView::Agents => Self::Agents,
            PrimaryView::Providers => Self::Providers,
            PrimaryView::Workflows => Self::Workflows,
        }
    }
}

/// Cross-thread desktop lifecycle & quick-action commands emitted by the system tray,
/// single-instance IPC listener, or macOS Dock reopen callback.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DesktopCommand {
    ShowOrFocus,
    HideToTray,
    OpenView(TrayViewTarget),
    OpenSettings,
    QuickAutoSync,
    RescanHost,
    Quit,
}

#[derive(Default)]
struct CommandQueue {
    commands: VecDeque<DesktopCommand>,
    quit_pending: bool,
    window_closed: bool,
}

/// Thread-safe, zero-idle-wakeup (`Condvar`) command bridge connecting single-instance wakeup IPC,
/// resident system tray actions, macOS `on_reopen`, and the GPUI main window/session loop.
#[derive(Clone, Default)]
pub struct DesktopCommandHub {
    inner: Arc<(Mutex<CommandQueue>, Condvar)>,
}

impl DesktopCommandHub {
    pub fn send(&self, cmd: DesktopCommand) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap();
        if cmd == DesktopCommand::Quit {
            state.quit_pending = true;
            state.commands.clear();
        } else if !state.quit_pending && state.commands.back() != Some(&cmd) {
            state.commands.push_back(cmd);
        }
        cvar.notify_all();
    }

    pub fn request_show(&self) {
        self.send(DesktopCommand::ShowOrFocus);
    }

    pub fn request_hide(&self) {
        self.send(DesktopCommand::HideToTray);
    }

    pub fn request_quit(&self) {
        self.send(DesktopCommand::Quit);
    }

    /// Returns a GUI-free wakeup callback suitable for `SingleInstanceGuard::acquire`.
    pub fn wake_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let hub = self.clone();
        Arc::new(move || hub.request_show())
    }

    pub fn is_quit_pending(&self) -> bool {
        self.inner.0.lock().unwrap().quit_pending
    }

    pub fn take_command(&self) -> Option<DesktopCommand> {
        let mut state = self.inner.0.lock().unwrap();
        if std::mem::take(&mut state.quit_pending) {
            state.commands.clear();
            return Some(DesktopCommand::Quit);
        }
        state.commands.pop_front()
    }

    pub fn reset_window_closed(&self) {
        let mut state = self.inner.0.lock().unwrap();
        state.window_closed = false;
    }

    /// Signals the in-window listener task to exit cleanly when the window is closing or hiding.
    pub fn notify_window_closing(&self) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap();
        state.window_closed = true;
        cvar.notify_all();
    }

    /// Blocks on `Condvar` (`0.0` idle wakeups/sec) while the main window is open until a
    /// command arrives or `notify_window_closing` returns `None`.
    pub fn wait_while_window_open(&self) -> Option<DesktopCommand> {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap();
        loop {
            if std::mem::take(&mut state.quit_pending) {
                state.commands.clear();
                return Some(DesktopCommand::Quit);
            }
            if state.window_closed {
                return None;
            }
            if let Some(cmd) = state.commands.pop_front() {
                return Some(cmd);
            }
            state = cvar.wait(state).unwrap();
        }
    }

    /// Waits up to `timeout` while the window is hidden in the system tray for the next command.
    pub fn wait_timeout_while_hidden(&self, timeout: Duration) -> Option<DesktopCommand> {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap();
        if std::mem::take(&mut state.quit_pending) {
            state.commands.clear();
            return Some(DesktopCommand::Quit);
        }
        if let Some(cmd) = state.commands.pop_front() {
            return Some(cmd);
        }
        let (mut state, _) = cvar.wait_timeout(state, timeout).unwrap();
        if std::mem::take(&mut state.quit_pending) {
            state.commands.clear();
            return Some(DesktopCommand::Quit);
        }
        state.commands.pop_front()
    }
}

/// Read-only status snapshot pushed into the resident tray for tooltip, badge dot, and menu copy.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TraySnapshot {
    pub locale: UiLocale,
    pub window_visible: bool,
    pub detected_agents: usize,
    pub total_agents: usize,
    pub managed_skills: usize,
    pub managed_mcps: usize,
    pub pending_attention: usize,
    pub update_available: Option<String>,
}

impl Default for TraySnapshot {
    fn default() -> Self {
        Self {
            locale: UiLocale::ZhCn,
            window_visible: true,
            detected_agents: 0,
            total_agents: 0,
            managed_skills: 0,
            managed_mcps: 0,
            pending_attention: 0,
            update_available: None,
        }
    }
}

impl TraySnapshot {
    #[inline]
    pub fn needs_attention(&self) -> bool {
        self.pending_attention > 0 || self.update_available.is_some()
    }

    pub fn tooltip_text(&self) -> String {
        if self.pending_attention > 0 {
            return match self.locale {
                UiLocale::ZhCn => {
                    format!("Preen — {} 项待同步或未纳管配置", self.pending_attention)
                }
                UiLocale::EnUs => format!(
                    "Preen — {} pending sync / unmanaged items",
                    self.pending_attention
                ),
            };
        }
        if let Some(ref ver) = self.update_available {
            return match self.locale {
                UiLocale::ZhCn => format!("Preen — 发现新版本 v{ver}"),
                UiLocale::EnUs => format!("Preen — Update v{ver} available"),
            };
        }
        match self.locale {
            UiLocale::ZhCn => format!(
                "Preen — {}/{} 客户端就绪 · {} Skills · {} MCP",
                self.detected_agents, self.total_agents, self.managed_skills, self.managed_mcps
            ),
            UiLocale::EnUs => format!(
                "Preen — {}/{} clients · {} Skills · {} MCP",
                self.detected_agents, self.total_agents, self.managed_skills, self.managed_mcps
            ),
        }
    }

    pub fn status_menu_label(&self) -> String {
        match self.locale {
            UiLocale::ZhCn => format!(
                "● {}/{} 客户端 · {} Skills · {} MCP",
                self.detected_agents, self.total_agents, self.managed_skills, self.managed_mcps
            ),
            UiLocale::EnUs => format!(
                "● {}/{} Clients · {} Skills · {} MCP",
                self.detected_agents, self.total_agents, self.managed_skills, self.managed_mcps
            ),
        }
    }

    pub fn pending_status_label(&self) -> Option<String> {
        if self.pending_attention == 0 {
            return None;
        }
        Some(match self.locale {
            UiLocale::ZhCn => format!("▲ {} 项待同步", self.pending_attention),
            UiLocale::EnUs => format!("▲ {} pending sync", self.pending_attention),
        })
    }

    pub fn show_hide_label(&self) -> &'static str {
        if self.window_visible {
            self.locale.tr("隐藏到托盘", "Hide to Tray")
        } else {
            self.locale.tr("显示主窗口", "Show Preen")
        }
    }

    pub fn quick_sync_label(&self) -> String {
        if self.pending_attention > 0 {
            match self.locale {
                UiLocale::ZhCn => format!("一键同步 ({})", self.pending_attention),
                UiLocale::EnUs => format!("Quick Sync ({})", self.pending_attention),
            }
        } else {
            self.locale.tr("一键同步", "Quick Sync").to_owned()
        }
    }

    pub fn rescan_label(&self) -> &'static str {
        self.locale.tr("重新扫描", "Rescan")
    }

    pub fn update_menu_label(&self) -> Option<String> {
        let ver = self.update_available.as_deref()?;
        let clean = truncate_menu_text(ver, 12);
        Some(match self.locale {
            UiLocale::ZhCn => format!("新版本 v{clean}…"),
            UiLocale::EnUs => format!("Update v{clean}…"),
        })
    }

    pub fn settings_label(&self) -> &'static str {
        self.locale.tr("设置…", "Settings…")
    }

    pub fn quit_label(&self) -> &'static str {
        self.locale.tr("退出 Preen", "Quit Preen")
    }
}

fn truncate_menu_text(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

struct SharedSnapshotState {
    revision: u64,
    snapshot: TraySnapshot,
    #[cfg(target_os = "linux")]
    shutdown: bool,
}

/// Thread-safe handle shared with views and background refreshers to inspect tray availability
/// and push deduplicated `TraySnapshot` updates.
#[derive(Clone)]
pub struct TrayController {
    available: Arc<AtomicBool>,
    snapshot_state: Arc<(Mutex<SharedSnapshotState>, Condvar)>,
    #[cfg(target_os = "linux")]
    linux: Arc<LinuxResidentTray>,
}

impl TrayController {
    #[inline]
    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> TraySnapshot {
        self.snapshot_state.0.lock().unwrap().snapshot.clone()
    }

    /// Pushes a new status snapshot into the resident tray (no-op when unchanged).
    pub fn update_snapshot(&self, snapshot: TraySnapshot) {
        let (lock, cvar) = &*self.snapshot_state;
        let mut guard = lock.lock().unwrap();
        if guard.snapshot == snapshot {
            return;
        }
        guard.snapshot = snapshot;
        guard.revision = guard.revision.wrapping_add(1);
        cvar.notify_all();
    }

    /// Updates only `window_visible` while preserving all other counters and locale.
    pub fn set_window_visible(&self, visible: bool) {
        let (lock, cvar) = &*self.snapshot_state;
        let mut guard = lock.lock().unwrap();
        if guard.snapshot.window_visible == visible {
            return;
        }
        guard.snapshot.window_visible = visible;
        guard.revision = guard.revision.wrapping_add(1);
        cvar.notify_all();
    }

    #[cfg(target_os = "linux")]
    pub async fn ensure_registered(&self) -> bool {
        if self.is_available() {
            return true;
        }
        let snap = self.snapshot();
        self.linux.try_register(&self.available, snap).await
    }

    #[cfg(not(target_os = "linux"))]
    pub async fn ensure_registered(&self) -> bool {
        self.is_available()
    }
}

/// Main-thread owner of the resident system tray; dropping it unregisters the tray icon on exit.
pub struct MainThreadTray {
    controller: TrayController,
    #[cfg(not(target_os = "linux"))]
    tray: Option<tray_icon::TrayIcon>,
    #[cfg(not(target_os = "linux"))]
    init_attempted: bool,
    #[cfg(not(target_os = "linux"))]
    applied_revision: u64,
    #[cfg(not(target_os = "linux"))]
    applied_attention: bool,
    #[cfg(not(target_os = "linux"))]
    commands: DesktopCommandHub,
}

impl MainThreadTray {
    pub fn new(commands: DesktopCommandHub, initial_snapshot: TraySnapshot) -> Self {
        let available = Arc::new(AtomicBool::new(false));
        #[cfg(not(target_os = "linux"))]
        let initial_attention = initial_snapshot.needs_attention();
        let snapshot_state = Arc::new((
            Mutex::new(SharedSnapshotState {
                revision: 1,
                #[cfg(target_os = "linux")]
                snapshot: initial_snapshot.clone(),
                #[cfg(not(target_os = "linux"))]
                snapshot: initial_snapshot,
                #[cfg(target_os = "linux")]
                shutdown: false,
            }),
            Condvar::new(),
        ));

        #[cfg(target_os = "linux")]
        {
            let linux = Arc::new(LinuxResidentTray {
                commands,
                handle: Mutex::new(None),
            });
            let controller = TrayController {
                available: Arc::clone(&available),
                snapshot_state: Arc::clone(&snapshot_state),
                linux: Arc::clone(&linux),
            };
            let _ = std::thread::Builder::new()
                .name("preen-tray-dbus".into())
                .spawn(move || {
                    run_linux_tray_worker(linux, available, snapshot_state, initial_snapshot);
                });
            Self { controller }
        }

        #[cfg(not(target_os = "linux"))]
        {
            let controller = TrayController {
                available,
                snapshot_state,
            };
            Self {
                controller,
                tray: None,
                init_attempted: false,
                applied_revision: 0,
                applied_attention: initial_attention,
                commands,
            }
        }
    }

    pub fn controller(&self) -> TrayController {
        self.controller.clone()
    }

    /// Initializes the native Windows (`Shell_NotifyIconW`) or macOS (`NSStatusBar`) tray icon
    /// once inside GPUI's `Application::run` callback (after Win32 STA OLE / `GPUIApplication` setup).
    pub fn ensure_initialized_on_ui_thread(&mut self) {
        #[cfg(not(target_os = "linux"))]
        if !self.init_attempted {
            self.init_attempted = true;
            let (rev, snapshot) = {
                let g = self.controller.snapshot_state.0.lock().unwrap();
                (g.revision, g.snapshot.clone())
            };
            if let Some(tray) = spawn_native_tray(self.commands.clone(), &snapshot) {
                self.applied_revision = rev;
                self.applied_attention = snapshot.needs_attention();
                self.tray = Some(tray);
                self.controller.available.store(true, Ordering::Release);
            }
        }
    }

    /// Applies any pending `TraySnapshot` updates on the main UI thread (required for Win32/AppKit;
    /// Linux updates asynchronously on its dedicated D-Bus worker thread).
    pub fn sync_if_needed(&mut self) {
        #[cfg(not(target_os = "linux"))]
        {
            let Some(tray) = self.tray.as_ref() else {
                return;
            };
            let (rev, snapshot) = {
                let g = self.controller.snapshot_state.0.lock().unwrap();
                if g.revision == self.applied_revision {
                    return;
                }
                (g.revision, g.snapshot.clone())
            };
            self.applied_revision = rev;

            let attention = snapshot.needs_attention();
            if attention != self.applied_attention {
                self.applied_attention = attention;
                if let Some(icon) = build_native_tray_icon(attention) {
                    let _ = tray.set_icon(Some(icon));
                }
            }
            let _ = tray.set_tooltip(Some(snapshot.tooltip_text()));
            if let Some(menu) = build_native_menu(&snapshot) {
                tray.set_menu(Some(Box::new(menu)));
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for MainThreadTray {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.controller.snapshot_state;
            let mut guard = lock.lock().unwrap();
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Ok(mut guard) = self.controller.linux.handle.lock()
            && let Some(handle) = guard.take()
        {
            drop(handle.shutdown());
        }
    }
}

/// Renders an RGBA icon at `size x size` from the bundled Preen PNG, optionally painting a crisp
/// bottom-right amber notification dot for drift/unmanaged/update attention states.
fn render_tray_rgba(size: u32, attention_dot: bool) -> Vec<u8> {
    let mut rgba = image::load_from_memory_with_format(APP_ICON_PNG, ImageFormat::Png)
        .expect("bundled Preen app icon is a valid PNG")
        .resize_exact(size, size, FilterType::Lanczos3)
        .into_rgba8()
        .into_raw();
    if attention_dot {
        paint_attention_dot(&mut rgba, size);
    }
    rgba
}

fn paint_attention_dot(rgba: &mut [u8], size: u32) {
    let s = size as f32;
    let cx = s * 0.78;
    let cy = s * 0.78;
    let dot_r = (s * 0.18).max(3.0);
    let halo_r = dot_r + (s * 0.055).max(1.2);

    // Amber `#F59E0B` dot with deep amethyst-dark `#14111C` halo ring.
    const DOT_RGB: [f32; 3] = [245.0, 158.0, 11.0];
    const HALO_RGB: [f32; 3] = [20.0, 17.0, 28.0];

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - cx;
            let dy = (y as f32 + 0.5) - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist > halo_r + 1.0 {
                continue;
            }
            let idx = ((y * size + x) * 4) as usize;
            let mut dst = [
                rgba[idx] as f32,
                rgba[idx + 1] as f32,
                rgba[idx + 2] as f32,
                rgba[idx + 3] as f32 / 255.0,
            ];

            // Blend dark halo first.
            let halo_cov = ((halo_r + 0.5 - dist).clamp(0.0, 1.0)) * 0.88;
            if halo_cov > 0.0 {
                dst = alpha_over(dst, HALO_RGB, halo_cov);
            }
            // Blend amber dot on top.
            let dot_cov = (dot_r + 0.5 - dist).clamp(0.0, 1.0);
            if dot_cov > 0.0 {
                dst = alpha_over(dst, DOT_RGB, dot_cov);
            }

            rgba[idx] = dst[0].round().clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = dst[1].round().clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = dst[2].round().clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = (dst[3] * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn alpha_over(dst: [f32; 4], src_rgb: [f32; 3], src_a: f32) -> [f32; 4] {
    let out_a = src_a + dst[3] * (1.0 - src_a);
    if out_a <= 1e-6 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let blend = |s: f32, d: f32| (s * src_a + d * dst[3] * (1.0 - src_a)) / out_a;
    [
        blend(src_rgb[0], dst[0]),
        blend(src_rgb[1], dst[1]),
        blend(src_rgb[2], dst[2]),
        out_a,
    ]
}

#[cfg(target_os = "linux")]
fn build_linux_icon_pixmaps(attention_dot: bool) -> Vec<ksni::Icon> {
    [24u32, 48u32]
        .into_iter()
        .map(|size| {
            let mut data = render_tray_rgba(size, attention_dot);
            // StatusNotifierItem uses ARGB32 in network byte order.
            for pixel in data.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1);
            }
            ksni::Icon {
                width: size as i32,
                height: size as i32,
                data,
            }
        })
        .collect()
}

#[cfg(target_os = "linux")]
static LINUX_ICONS_SYNCED: LazyLock<Vec<ksni::Icon>> =
    LazyLock::new(|| build_linux_icon_pixmaps(false));
#[cfg(target_os = "linux")]
static LINUX_ICONS_ATTENTION: LazyLock<Vec<ksni::Icon>> =
    LazyLock::new(|| build_linux_icon_pixmaps(true));

#[cfg(target_os = "linux")]
struct LinuxResidentTray {
    commands: DesktopCommandHub,
    handle: Mutex<Option<ksni::Handle<PreenSniTray>>>,
}

#[cfg(target_os = "linux")]
impl LinuxResidentTray {
    async fn try_register(&self, available: &Arc<AtomicBool>, snapshot: TraySnapshot) -> bool {
        use ksni::TrayMethods;

        if available.load(Ordering::Acquire) {
            return true;
        }
        let tray = PreenSniTray {
            commands: self.commands.clone(),
            available: Arc::clone(available),
            snapshot,
        };
        let Ok(new_handle) = tray.spawn().await else {
            return false;
        };
        let mut guard = self.handle.lock().unwrap();
        if guard.is_some() && available.load(Ordering::Acquire) {
            drop(new_handle.shutdown());
        } else {
            if let Some(old_handle) = guard.replace(new_handle) {
                drop(old_handle.shutdown());
            }
            available.store(true, Ordering::Release);
        }
        true
    }
}

#[cfg(target_os = "linux")]
fn run_linux_tray_worker(
    linux: Arc<LinuxResidentTray>,
    available: Arc<AtomicBool>,
    snapshot_state: Arc<(Mutex<SharedSnapshotState>, Condvar)>,
    initial_snapshot: TraySnapshot,
) {
    futures_lite::future::block_on(linux.try_register(&available, initial_snapshot));

    let mut applied_rev = 1u64;
    let (lock, cvar) = &*snapshot_state;
    loop {
        let next_snapshot = {
            let mut guard = lock.lock().unwrap();
            while !guard.shutdown && guard.revision == applied_rev {
                guard = cvar.wait(guard).unwrap();
            }
            if guard.shutdown {
                break;
            }
            applied_rev = guard.revision;
            guard.snapshot.clone()
        };

        let handle = linux.handle.lock().unwrap().clone();
        if let Some(handle) = handle {
            let _ = futures_lite::future::block_on(handle.update(move |tray| {
                tray.snapshot = next_snapshot;
            }));
        }
    }
}

#[cfg(target_os = "linux")]
struct PreenSniTray {
    commands: DesktopCommandHub,
    available: Arc<AtomicBool>,
    snapshot: TraySnapshot,
}

#[cfg(target_os = "linux")]
fn escape_ksni_label(label: &str) -> String {
    label.replace('_', "__")
}

#[cfg(target_os = "linux")]
impl ksni::Tray for PreenSniTray {
    fn id(&self) -> String {
        APP_ID.into()
    }

    fn title(&self) -> String {
        APP_NAME.into()
    }

    fn status(&self) -> ksni::Status {
        if self.snapshot.needs_attention() {
            ksni::Status::NeedsAttention
        } else {
            ksni::Status::Active
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        if self.snapshot.needs_attention() {
            LINUX_ICONS_ATTENTION.clone()
        } else {
            LINUX_ICONS_SYNCED.clone()
        }
    }

    fn attention_icon_pixmap(&self) -> Vec<ksni::Icon> {
        LINUX_ICONS_ATTENTION.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            icon_pixmap: self.icon_pixmap(),
            title: APP_NAME.into(),
            description: self.snapshot.tooltip_text(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _: i32, _: i32) {
        self.commands.request_show();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};

        let s = &self.snapshot;
        let toggle_is_hide = s.window_visible;
        let mut items: Vec<MenuItem<Self>> = Vec::with_capacity(11);

        // 1. Top: Read-Only Live Status Info
        items.push(
            StandardItem {
                label: escape_ksni_label(&s.status_menu_label()),
                enabled: false,
                ..Default::default()
            }
            .into(),
        );
        if let Some(pending_line) = s.pending_status_label() {
            items.push(
                StandardItem {
                    label: escape_ksni_label(&pending_line),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(MenuItem::Separator);

        // 2. Middle: High-Frequency Operations (compact width)
        items.push(
            StandardItem {
                label: escape_ksni_label(s.show_hide_label()),
                activate: Box::new(move |tray: &mut Self| {
                    if toggle_is_hide {
                        tray.commands.request_hide();
                    } else {
                        tray.commands.request_show();
                    }
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: escape_ksni_label(&s.quick_sync_label()),
                activate: Box::new(|tray: &mut Self| {
                    tray.commands.send(DesktopCommand::QuickAutoSync);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: escape_ksni_label(s.rescan_label()),
                activate: Box::new(|tray: &mut Self| {
                    tray.commands.send(DesktopCommand::RescanHost);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(MenuItem::Separator);

        // 3. Bottom: Update Notice / Settings / Exit
        if let Some(update_label) = s.update_menu_label() {
            items.push(
                StandardItem {
                    label: escape_ksni_label(&update_label),
                    activate: Box::new(|tray: &mut Self| {
                        tray.commands.send(DesktopCommand::OpenSettings);
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        items.push(
            StandardItem {
                label: escape_ksni_label(s.settings_label()),
                activate: Box::new(|tray: &mut Self| {
                    tray.commands.send(DesktopCommand::OpenSettings);
                }),
                ..Default::default()
            }
            .into(),
        );
        items.push(
            StandardItem {
                label: escape_ksni_label(s.quit_label()),
                activate: Box::new(|tray: &mut Self| tray.commands.request_quit()),
                ..Default::default()
            }
            .into(),
        );

        items
    }

    fn watcher_online(&self) {
        self.available.store(true, Ordering::Release);
    }

    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        // GNOME Shell disables extensions (including AppIndicator / StatusNotifierWatcher) on
        // screen lock and re-enables them on unlock. Keep the resident service alive so ksni
        // automatically re-registers when the watcher returns, without waking a hidden window.
        self.available.store(false, Ordering::Release);
        true
    }
}

#[cfg(not(target_os = "linux"))]
const NATIVE_TRAY_ICON_SIZE: u32 = 48;

#[cfg(not(target_os = "linux"))]
static NATIVE_RGBA_SYNCED: LazyLock<Vec<u8>> =
    LazyLock::new(|| render_tray_rgba(NATIVE_TRAY_ICON_SIZE, false));
#[cfg(not(target_os = "linux"))]
static NATIVE_RGBA_ATTENTION: LazyLock<Vec<u8>> =
    LazyLock::new(|| render_tray_rgba(NATIVE_TRAY_ICON_SIZE, true));

#[cfg(not(target_os = "linux"))]
fn build_native_tray_icon(attention: bool) -> Option<tray_icon::Icon> {
    let bytes = if attention {
        NATIVE_RGBA_ATTENTION.clone()
    } else {
        NATIVE_RGBA_SYNCED.clone()
    };
    tray_icon::Icon::from_rgba(bytes, NATIVE_TRAY_ICON_SIZE, NATIVE_TRAY_ICON_SIZE).ok()
}

#[cfg(not(target_os = "linux"))]
fn build_native_menu(snapshot: &TraySnapshot) -> Option<tray_icon::menu::Menu> {
    use tray_icon::menu::{Menu, MenuItem, PredefinedMenuItem};

    let menu = Menu::new();

    // 1. Top: Read-Only Live Status Info
    let status_item = MenuItem::with_id(MENU_ID_STATUS, snapshot.status_menu_label(), false, None);
    menu.append(&status_item).ok()?;
    if let Some(pending_line) = snapshot.pending_status_label() {
        let pending_item = MenuItem::with_id(MENU_ID_STATUS_PENDING, pending_line, false, None);
        menu.append(&pending_item).ok()?;
    }
    menu.append(&PredefinedMenuItem::separator()).ok()?;

    // 2. Middle: High-Frequency Operations
    let toggle_item = MenuItem::with_id(
        if snapshot.window_visible {
            MENU_ID_HIDE
        } else {
            MENU_ID_SHOW
        },
        snapshot.show_hide_label(),
        true,
        None,
    );
    let auto_sync_item =
        MenuItem::with_id(MENU_ID_AUTO_SYNC, snapshot.quick_sync_label(), true, None);
    let rescan_item = MenuItem::with_id(MENU_ID_RESCAN, snapshot.rescan_label(), true, None);
    menu.append_items(&[&toggle_item, &auto_sync_item, &rescan_item])
        .ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;

    // 3. Bottom: Update Notice / Settings / Exit
    if let Some(update_label) = snapshot.update_menu_label() {
        let update_item = MenuItem::with_id(MENU_ID_UPDATE, update_label, true, None);
        menu.append(&update_item).ok()?;
    }
    let settings_item = MenuItem::with_id(MENU_ID_SETTINGS, snapshot.settings_label(), true, None);
    let quit_item = MenuItem::with_id(MENU_ID_QUIT, snapshot.quit_label(), true, None);
    menu.append_items(&[&settings_item, &quit_item]).ok()?;

    Some(menu)
}

#[cfg(not(target_os = "linux"))]
fn spawn_native_tray(
    commands: DesktopCommandHub,
    snapshot: &TraySnapshot,
) -> Option<tray_icon::TrayIcon> {
    use tray_icon::{
        MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent, menu::MenuEvent,
    };

    let icon = build_native_tray_icon(snapshot.needs_attention())?;
    let menu = build_native_menu(snapshot)?;
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(cfg!(target_os = "macos"))
        .with_autosave_name(APP_ID)
        .with_tooltip(snapshot.tooltip_text())
        .with_icon(icon)
        .build()
        .ok()?;

    let cmd_menu = commands.clone();
    std::thread::Builder::new()
        .name("preen-tray-menu".into())
        .spawn(move || {
            let recv = MenuEvent::receiver();
            while let Ok(ev) = recv.recv() {
                match ev.id().0.as_str() {
                    MENU_ID_SHOW => cmd_menu.request_show(),
                    MENU_ID_HIDE => cmd_menu.request_hide(),
                    MENU_ID_AUTO_SYNC => cmd_menu.send(DesktopCommand::QuickAutoSync),
                    MENU_ID_RESCAN => cmd_menu.send(DesktopCommand::RescanHost),
                    MENU_ID_UPDATE | MENU_ID_SETTINGS => {
                        cmd_menu.send(DesktopCommand::OpenSettings)
                    }
                    MENU_ID_QUIT => cmd_menu.request_quit(),
                    _ => {}
                }
            }
        })
        .ok()?;

    if !cfg!(target_os = "macos") {
        std::thread::Builder::new()
            .name("preen-tray-click".into())
            .spawn(move || {
                let recv = TrayIconEvent::receiver();
                while let Ok(ev) = recv.recv() {
                    let should_open = matches!(
                        ev,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } | TrayIconEvent::DoubleClick {
                            button: MouseButton::Left,
                            ..
                        }
                    );
                    if should_open {
                        commands.request_show();
                    }
                }
            })
            .ok()?;
    }

    Some(tray)
}

/// Drains the main thread's Win32 message queue while GPUI's window loop is paused in the system
/// tray so `tray-icon`'s hidden message HWND processes clicks and context menus without delay.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn pump_windows_tray_messages() {
    #[repr(C)]
    #[derive(Default)]
    struct PointW {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct MsgW {
        hwnd: *mut core::ffi::c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: PointW,
    }
    const PM_REMOVE: u32 = 0x0001;
    unsafe extern "system" {
        fn PeekMessageW(
            lp_msg: *mut MsgW,
            h_wnd: *mut core::ffi::c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
            w_remove_msg: u32,
        ) -> i32;
        fn TranslateMessage(lp_msg: *const MsgW) -> i32;
        fn DispatchMessageW(lp_msg: *const MsgW) -> isize;
    }
    // SAFETY: Standard Win32 main-thread message pump for `tray-icon`'s hidden HWND.
    unsafe {
        let mut msg = MsgW::default();
        while PeekMessageW(&mut msg, core::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(windows))]
pub fn pump_windows_tray_messages() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_hub_prioritizes_quit_dedups_and_unblocks_on_close() {
        let hub = DesktopCommandHub::default();
        assert_eq!(hub.take_command(), None);

        hub.request_show();
        hub.request_show(); // deduped consecutive duplicate
        hub.send(DesktopCommand::OpenView(TrayViewTarget::Skills));
        assert_eq!(hub.take_command(), Some(DesktopCommand::ShowOrFocus));
        assert_eq!(
            hub.take_command(),
            Some(DesktopCommand::OpenView(TrayViewTarget::Skills))
        );
        assert_eq!(hub.take_command(), None);

        // Quit preempts pending commands.
        hub.send(DesktopCommand::RescanHost);
        hub.request_quit();
        assert_eq!(hub.take_command(), Some(DesktopCommand::Quit));
        assert_eq!(hub.take_command(), None);

        // `notify_window_closing` unblocks `wait_while_window_open`.
        let hub_bg = hub.clone();
        let waiter = std::thread::spawn(move || hub_bg.wait_while_window_open());
        hub.notify_window_closing();
        assert_eq!(waiter.join().unwrap(), None);

        hub.reset_window_closed();
        let wake = hub.wake_callback();
        wake();
        assert_eq!(hub.take_command(), Some(DesktopCommand::ShowOrFocus));
    }

    #[test]
    fn tray_snapshot_copy_and_attention_dot_render_cleanly() {
        let mut snap = TraySnapshot {
            locale: UiLocale::ZhCn,
            window_visible: true,
            detected_agents: 5,
            total_agents: 14,
            managed_skills: 8,
            managed_mcps: 3,
            pending_attention: 0,
            update_available: None,
        };
        assert!(!snap.needs_attention());
        assert!(snap.tooltip_text().contains("5/14"));
        assert_eq!(snap.status_menu_label(), "● 5/14 客户端 · 8 Skills · 3 MCP");
        assert_eq!(snap.pending_status_label(), None);
        assert_eq!(snap.show_hide_label(), "隐藏到托盘");
        assert_eq!(snap.quick_sync_label(), "一键同步");
        assert_eq!(snap.rescan_label(), "重新扫描");
        assert_eq!(snap.settings_label(), "设置…");

        snap.pending_attention = 2;
        snap.window_visible = false;
        assert!(snap.needs_attention());
        assert!(snap.tooltip_text().contains("2"));
        assert_eq!(snap.pending_status_label().as_deref(), Some("▲ 2 项待同步"));
        assert_eq!(snap.show_hide_label(), "显示主窗口");
        assert_eq!(snap.quick_sync_label(), "一键同步 (2)");

        snap.locale = UiLocale::EnUs;
        snap.update_available = Some("0.3.1".into());
        assert_eq!(snap.show_hide_label(), "Show Preen");
        assert_eq!(snap.quick_sync_label(), "Quick Sync (2)");
        assert_eq!(snap.rescan_label(), "Rescan");
        assert_eq!(snap.update_menu_label().as_deref(), Some("Update v0.3.1…"));

        let clean = render_tray_rgba(48, false);
        let badged = render_tray_rgba(48, true);
        assert_eq!(clean.len(), 48 * 48 * 4);
        assert_eq!(badged.len(), 48 * 48 * 4);
        assert_ne!(
            clean, badged,
            "attention badge dot must alter rendered icon"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_sni_watcher_offline_preserves_service_and_tracks_availability() {
        use ksni::Tray;

        let hub = DesktopCommandHub::default();
        let available = Arc::new(AtomicBool::new(true));
        let mut tray = PreenSniTray {
            commands: hub.clone(),
            available: Arc::clone(&available),
            snapshot: TraySnapshot::default(),
        };

        assert!(tray.watcher_offline(ksni::OfflineReason::No));
        assert!(!available.load(Ordering::Acquire));
        assert_eq!(hub.take_command(), None);

        tray.watcher_online();
        assert!(available.load(Ordering::Acquire));
        assert_eq!(hub.take_command(), None);

        tray.activate(0, 0);
        assert_eq!(hub.take_command(), Some(DesktopCommand::ShowOrFocus));
        assert_eq!(tray.status(), ksni::Status::Active);

        tray.snapshot.pending_attention = 1;
        assert_eq!(tray.status(), ksni::Status::NeedsAttention);
    }
}
