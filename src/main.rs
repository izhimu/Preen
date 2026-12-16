#![forbid(unsafe_code)]
#![cfg_attr(
    all(target_os = "windows", feature = "gui", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    if let Err(err) = preen::cli::run() {
        eprintln!("错误: {err:#}");
        std::process::exit(1);
    }
}
