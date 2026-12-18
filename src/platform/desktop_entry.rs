//! Linux XDG `.desktop` menu entry, desktop shortcut, and `hicolor` / `pixmaps` icon integration
//! (`preen --install-desktop`), supporting portable binaries, AppImages, and system packages
//! without hijacking DEB/RPM installations or local source builds.

use std::{
    env,
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::SystemTime,
};

use anyhow::{Context, Result};
use tempfile::NamedTempFile;

use crate::platform::resolve_home_dir;

pub const APP_ID: &str = "dev.preen.desktop";
const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");
const APP_ICON_SVG: &[u8] = include_bytes!("../../assets/logo.svg");
const DESKTOP_ENTRY_TEMPLATE: &str =
    include_str!("../../packaging/linux/dev.preen.desktop.desktop");

/// Explicitly installs user-scoped XDG icons, application menu entry, and Desktop shortcut
/// (invoked by `preen --install-desktop`).
pub fn install() -> Result<()> {
    let executable = resolve_executable_path().context("无法确定 Preen 的可执行文件路径")?;
    let executable = executable
        .to_str()
        .context("Preen 的可执行文件路径必须是有效的 UTF-8")?;
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let data_dir = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| home.as_ref().map(|home| home.join(".local/share")))
        .context("没有可用的 XDG_DATA_HOME 或 HOME")?;

    let theme = data_dir.join("icons/hicolor");
    install_file(
        &theme.join(format!("scalable/apps/{APP_ID}.svg")),
        APP_ICON_SVG,
        0o644,
    )?;
    install_file(
        &theme.join(format!("512x512/apps/{APP_ID}.png")),
        APP_ICON_PNG,
        0o644,
    )?;
    install_file(
        &data_dir.join(format!("pixmaps/{APP_ID}.png")),
        APP_ICON_PNG,
        0o644,
    )?;
    if let Ok(dir_file) = fs::File::open(&theme) {
        let _ = dir_file.set_modified(SystemTime::now());
    }

    let filename = format!("{APP_ID}.desktop");
    let entry = render_desktop_entry(executable);
    let menu_entry = data_dir.join("applications").join(&filename);
    install_file(&menu_entry, entry.as_bytes(), 0o644)?;
    println!("已安装应用菜单入口 {}", menu_entry.display());

    if let Some(desktop) = desktop_directory(home.as_deref()) {
        let shortcut = desktop.join(filename);
        install_file(&shortcut, entry.as_bytes(), 0o755)?;
        let _ = Command::new("gio")
            .args(["set", "-t", "string"])
            .arg(&shortcut)
            .args(["metadata::trusted", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output();
        println!("已安装桌面快捷方式 {}", shortcut.display());
    }
    Ok(())
}

/// Ensures Preen's `hicolor`/`pixmaps` icons (and `.desktop` file on portable/AppImage release
/// builds) are registered under `$XDG_DATA_HOME` when no system package desktop entry exists.
pub fn ensure_linux_desktop_integration() {
    let Ok(home_dir) = resolve_home_dir() else {
        return;
    };
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir.join(".local/share"));

    let system_desktop_exists =
        system_desktop_entry_exists_in(env::var_os("XDG_DATA_DIRS").as_deref(), &data_home);
    if system_desktop_exists {
        return;
    }

    let svg_path = data_home
        .join("icons/hicolor/scalable/apps")
        .join(format!("{APP_ID}.svg"));
    let png_path = data_home
        .join("icons/hicolor/512x512/apps")
        .join(format!("{APP_ID}.png"));
    let pixmap_path = data_home.join("pixmaps").join(format!("{APP_ID}.png"));

    let write_if_changed = |path: &Path, bytes: &[u8]| -> bool {
        if fs::read(path).ok().as_deref() == Some(bytes) {
            return false;
        }
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, bytes).is_ok()
    };

    let mut icons_changed = false;
    icons_changed |= write_if_changed(&svg_path, APP_ICON_SVG);
    icons_changed |= write_if_changed(&png_path, APP_ICON_PNG);
    icons_changed |= write_if_changed(&pixmap_path, APP_ICON_PNG);

    let desktop_path = data_home
        .join("applications")
        .join(format!("{APP_ID}.desktop"));
    let user_desktop_exists = desktop_path.is_file();

    let mut desktop_changed = false;
    if should_auto_write_linux_desktop_entry(
        option_env!("PREEN_RELEASE_BUILD"),
        system_desktop_exists,
        user_desktop_exists,
    ) {
        let exe_str = resolve_executable_path()
            .ok()
            .and_then(|p| fs::canonicalize(&p).ok().or(Some(p)))
            .and_then(|p| p.to_str().map(str::to_owned))
            .unwrap_or_else(|| "preen".to_string());
        let desktop_content = render_desktop_entry(&exe_str);
        if fs::read(&desktop_path).ok().as_deref() != Some(desktop_content.as_bytes()) {
            desktop_changed =
                install_file(&desktop_path, desktop_content.as_bytes(), 0o644).is_ok();
        }
    }

    if icons_changed || desktop_changed {
        let hicolor_dir = data_home.join("icons/hicolor");
        let apps_dir = data_home.join("applications");
        if icons_changed && let Ok(dir_file) = fs::File::open(&hicolor_dir) {
            let _ = dir_file.set_modified(SystemTime::now());
        }
        if desktop_changed && let Ok(dir_file) = fs::File::open(&apps_dir) {
            let _ = dir_file.set_modified(SystemTime::now());
        }
        std::thread::spawn(move || {
            if icons_changed {
                let _ = Command::new("gtk-update-icon-cache")
                    .args(["-f", "-t"])
                    .arg(&hicolor_dir)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            if desktop_changed {
                let _ = Command::new("update-desktop-database")
                    .arg(&apps_dir)
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        });
    }
}

pub fn render_desktop_entry(executable: &str) -> String {
    DESKTOP_ENTRY_TEMPLATE.replacen(
        "Exec=/usr/bin/preen",
        &format!("Exec={}", exec_value(executable)),
        1,
    )
}

pub fn exec_value(executable: &str) -> String {
    let mut value = String::new();
    // '=' is disallowed in the executable name, and some launchers check it before expanding '%%'.
    if executable.contains(['=', '%']) {
        value.push_str(r#"/bin/sh -c "exec \"\$1\"" preen "#);
    }
    value.push('"');
    for character in executable.chars() {
        match character {
            '\\' => value.push_str(r"\\\\"),
            '"' | '$' | '`' => {
                value.push_str(r"\\");
                value.push(character);
            }
            '%' => value.push_str("%%"),
            '\n' => value.push_str(r"\n"),
            '\r' => value.push_str(r"\r"),
            '\t' => value.push_str(r"\t"),
            _ => value.push(character),
        }
    }
    value.push('"');
    value
}

fn resolve_executable_path() -> Result<PathBuf> {
    if let Some(appimage) = env::var_os("APPIMAGE").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(appimage);
        if path.is_absolute() {
            return Ok(path);
        }
    }
    env::current_exe().context("无法获取当前可执行文件路径")
}

fn desktop_directory(home: Option<&Path>) -> Option<PathBuf> {
    Command::new("xdg-user-dir")
        .arg("DESKTOP")
        .stdin(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|path| PathBuf::from(path.trim_end_matches('\n')))
        .or_else(|| home.map(|home| home.join("Desktop")))
        .filter(|path| path.is_absolute() && Some(path.as_path()) != home && path.is_dir())
}

fn install_file(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("桌面文件缺少父目录")?;
    fs::create_dir_all(parent).with_context(|| format!("无法创建 {}", parent.display()))?;
    let mut temporary = NamedTempFile::new_in(parent)?;
    temporary.write_all(contents)?;
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temporary
        .persist(path)
        .with_context(|| format!("无法安装 {}", path.display()))?;
    Ok(())
}

pub(crate) fn system_desktop_entry_exists_in(
    xdg_data_dirs: Option<&OsStr>,
    data_home: &Path,
) -> bool {
    let raw = xdg_data_dirs
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| OsStr::new("/usr/local/share:/usr/share"));
    let rel = format!("applications/{APP_ID}.desktop");
    let canonical_home = fs::canonicalize(data_home).ok();
    env::split_paths(raw)
        .filter(|dir| dir.is_absolute() && dir != data_home)
        .filter(|dir| {
            canonical_home
                .as_ref()
                .is_none_or(|home| fs::canonicalize(dir).ok().as_ref() != Some(home))
        })
        .any(|dir| dir.join(&rel).is_file())
}

pub(crate) fn should_auto_write_linux_desktop_entry(
    release_build: Option<&str>,
    system_desktop_exists: bool,
    user_desktop_exists: bool,
) -> bool {
    if system_desktop_exists {
        return false;
    }
    match release_build {
        Some("1" | "appimage") => true,
        // Bootstrap a user `.desktop` entry on local builds ONLY when no system or user entry
        // exists yet (so Wayland/GNOME/KDE compositors can resolve `app_id -> Icon`), without
        // ever hijacking an already-installed user or system `.desktop` launcher.
        None => !user_desktop_exists,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_desktop_entry_escapes_special_characters() {
        let rendered = render_desktop_entry("/opt/My Apps/preen");
        assert!(rendered.contains("Exec=\"/opt/My Apps/preen\""));
        assert!(rendered.contains("Icon=dev.preen.desktop"));

        let escaped = exec_value("/tmp/a=b%c/preen");
        assert!(escaped.starts_with(r#"/bin/sh -c "exec \"\$1\"" preen "#));
        assert!(escaped.contains("%%"));
    }

    #[test]
    fn linux_desktop_auto_integration_bootstraps_missing_entry_without_hijacking() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let data_home = tmp.path().join("local-share");
        let sys_share = tmp.path().join("usr-share");
        fs::create_dir_all(data_home.join("applications")).unwrap();
        fs::create_dir_all(sys_share.join("applications")).unwrap();

        fs::write(
            data_home
                .join("applications")
                .join(format!("{APP_ID}.desktop")),
            b"[Desktop Entry]\n",
        )
        .unwrap();
        let dirs_with_home = env::join_paths([&data_home, &sys_share]).unwrap();
        assert!(!system_desktop_entry_exists_in(
            Some(&dirs_with_home),
            &data_home
        ));

        fs::write(
            sys_share
                .join("applications")
                .join(format!("{APP_ID}.desktop")),
            b"[Desktop Entry]\n",
        )
        .unwrap();
        assert!(system_desktop_entry_exists_in(
            Some(&dirs_with_home),
            &data_home
        ));

        // Local build bootstraps user `.desktop` ONLY when neither system nor user entry exists.
        assert!(should_auto_write_linux_desktop_entry(None, false, false));
        assert!(!should_auto_write_linux_desktop_entry(None, false, true));
        assert!(!should_auto_write_linux_desktop_entry(None, true, false));
        assert!(!should_auto_write_linux_desktop_entry(
            Some("deb"),
            false,
            false
        ));
        assert!(!should_auto_write_linux_desktop_entry(
            Some("rpm"),
            false,
            false
        ));
        assert!(should_auto_write_linux_desktop_entry(
            Some("1"),
            false,
            true
        ));
        assert!(should_auto_write_linux_desktop_entry(
            Some("appimage"),
            false,
            true
        ));
        assert!(!should_auto_write_linux_desktop_entry(
            Some("1"),
            true,
            false
        ));
    }
}
