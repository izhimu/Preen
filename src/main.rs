#![forbid(unsafe_code)]
#![cfg_attr(
    all(target_os = "windows", feature = "gui", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    preen::i18n::Language::detect_env().set_global();
    preen::platform::windows_entry::configure_windows_gpui_defaults();
    preen::platform::windows_entry::attach_windows_parent_console_if_cli();
    preen::platform::windows_entry::install_windows_gui_panic_hook();

    if let Err(err) = preen::cli::run() {
        preen::platform::windows_entry::report_fatal_startup_error(&err);
        std::process::exit(1);
    }
}
