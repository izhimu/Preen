//! Win32 GUI-subsystem parent-console re-attachment and modal crash/error reporting.
//!
//! Because release GUI builds on Windows set `#![windows_subsystem = "windows"]`, CLI invocations
//! (`preen scan`, `preen --version`, etc.) attach to the parent console when stdout/stderr are not
//! already redirected, while double-click GUI crashes display a native error dialog and append to
//! `desktop-crash.log`.

#[cfg(all(windows, feature = "gui"))]
use crate::platform::PreenPaths;
#[cfg(all(windows, feature = "gui"))]
use std::io::Write;
#[cfg(all(windows, feature = "gui"))]
use std::path::PathBuf;

/// Applies Windows GPUI defaults prior to window/app initialization.
pub fn configure_windows_gpui_defaults() {
    // Windows uses frameless custom window controls paired with DirectComposition so DWM
    // Acrylic / backdrop blur renders cleanly. Legacy RDP/software VMs can opt out via
    // `GPUI_DISABLE_DIRECT_COMPOSITION=1`.
}

#[cfg(all(windows, feature = "gui"))]
fn has_non_handoff_cli_args() -> bool {
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        if arg == "--after-update-pid" {
            let _ = it.next();
            continue;
        }
        if arg.starts_with("--after-update-pid=") {
            continue;
        }
        return true;
    }
    false
}

/// Re-attaches to the parent console on Windows when `preen.exe` is invoked with CLI arguments
/// and stdout/stderr are not already redirected pipes.
#[cfg(all(windows, feature = "gui"))]
#[allow(unsafe_code)]
pub fn attach_windows_parent_console_if_cli() {
    if !has_non_handoff_cli_args() {
        return;
    }

    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6;
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    const FILE_TYPE_UNKNOWN: u32 = 0;

    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn GetStdHandle(n_std_handle: u32) -> *mut core::ffi::c_void;
        fn SetStdHandle(n_std_handle: u32, h_handle: *mut core::ffi::c_void) -> i32;
        fn GetFileType(h_file: *mut core::ffi::c_void) -> u32;
    }

    // SAFETY: Standard Win32 `kernel32` handle inspection & restoration around `AttachConsole`.
    unsafe {
        let is_valid_handle = |h: *mut core::ffi::c_void| -> bool {
            !h.is_null() && (h as isize) != -1 && GetFileType(h) != FILE_TYPE_UNKNOWN
        };
        let saved_in = GetStdHandle(STD_INPUT_HANDLE);
        let saved_out = GetStdHandle(STD_OUTPUT_HANDLE);
        let saved_err = GetStdHandle(STD_ERROR_HANDLE);
        let has_in = is_valid_handle(saved_in);
        let has_out = is_valid_handle(saved_out);
        let has_err = is_valid_handle(saved_err);

        // Preserve already-redirected pipes (e.g., PowerShell `invoke-cli.ps1` or CI captures).
        if has_out && has_err {
            return;
        }

        if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
            if has_in {
                let _ = SetStdHandle(STD_INPUT_HANDLE, saved_in);
            }
            if has_out {
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, saved_out);
            }
            if has_err {
                let _ = SetStdHandle(STD_ERROR_HANDLE, saved_err);
            }
        }
    }
}

#[cfg(not(all(windows, feature = "gui")))]
pub fn attach_windows_parent_console_if_cli() {}

#[cfg(all(windows, feature = "gui"))]
#[allow(unsafe_code)]
fn is_windows_gui_invocation_without_console() -> bool {
    unsafe extern "system" {
        fn GetConsoleWindow() -> *mut core::ffi::c_void;
    }
    // SAFETY: `GetConsoleWindow` takes no arguments and returns NULL when no console is attached.
    let has_console = !unsafe { GetConsoleWindow() }.is_null();
    if has_console {
        return false;
    }
    !has_non_handoff_cli_args()
}

#[cfg(all(windows, feature = "gui"))]
fn write_windows_startup_error_log(kind: &str, details: &str) -> Option<PathBuf> {
    let dir = PreenPaths::resolve().ok()?.data_dir;
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("desktop-crash.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(
            file,
            "Preen v{} ({kind}):\n{details}\n",
            env!("CARGO_PKG_VERSION")
        );
    }
    Some(log_path)
}

#[cfg(all(windows, feature = "gui"))]
#[allow(unsafe_code)]
fn show_windows_error_message_box(title: &str, body: &str) {
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    const MB_SETFOREGROUND: u32 = 0x0001_0000;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            lp_text: *const u16,
            lp_caption: *const u16,
            u_type: u32,
        ) -> i32;
    }

    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let body_w: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Null-terminated UTF-16 buffers remain valid for the duration of `MessageBoxW`.
    unsafe {
        let _ = MessageBoxW(
            core::ptr::null_mut(),
            body_w.as_ptr(),
            title_w.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

/// Installs a panic hook that writes `desktop-crash.log` and shows a Win32 error box on GUI
/// launches without an attached console.
#[cfg(all(windows, feature = "gui"))]
pub fn install_windows_gui_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prev(info);
        let msg = info.to_string();
        let _ = write_windows_startup_error_log("PANIC", &msg);
        if is_windows_gui_invocation_without_console() {
            let body = format!("Preen 桌面端遇到未预期错误：\n\n{msg}");
            show_windows_error_message_box("Preen 启动异常", &body);
        }
    }));
}

#[cfg(not(all(windows, feature = "gui")))]
pub fn install_windows_gui_panic_hook() {}

/// Reports fatal startup/CLI errors to stderr (and via a native dialog for console-less Windows GUI launches).
pub fn report_fatal_startup_error(err: &anyhow::Error) {
    eprintln!("错误: {err:#}");
    #[cfg(all(windows, feature = "gui"))]
    if is_windows_gui_invocation_without_console() {
        let details = format!("{err:#}");
        let _ = write_windows_startup_error_log("ERROR", &details);
        let body = format!("Preen 启动失败：\n\n{details}");
        show_windows_error_message_box("Preen 无法打开", &body);
    }
}
