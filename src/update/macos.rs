use super::*;
use std::{
    fs::{self, File, Metadata, Permissions},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;

#[derive(Clone, PartialEq, Eq)]
enum Format {
    AppBundle { app_path: PathBuf },
    HeadlessTar,
}

pub(super) struct Installation {
    format: Format,
    exe_path: PathBuf,
    identity: (u64, u64),
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

struct DmgMountGuard {
    mount_point: PathBuf,
    active: bool,
}

impl DmgMountGuard {
    fn attach(dmg_path: &Path, mount_point: PathBuf) -> Result<Self> {
        fs::create_dir_all(&mount_point)?;
        run_command_output(
            Command::new("/usr/bin/hdiutil")
                .args([
                    "attach",
                    "-readonly",
                    "-nobrowse",
                    "-noautoopen",
                    "-mountpoint",
                ])
                .arg(&mount_point)
                .arg(dmg_path),
        )
        .context("无法挂载下载的 macOS DMG 磁盘映像")?;
        Ok(Self {
            mount_point,
            active: true,
        })
    }

    fn detach_now(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let ok = Command::new("/usr/bin/hdiutil")
            .arg("detach")
            .arg(&self.mount_point)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|st| st.success());
        if !ok {
            let _ = Command::new("/usr/bin/hdiutil")
                .args(["detach", "-force"])
                .arg(&self.mount_point)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl Drop for DmgMountGuard {
    fn drop(&mut self) {
        self.detach_now();
    }
}

impl Installation {
    pub(super) const fn default_build_tag(&self) -> Option<&'static str> {
        match self.format {
            Format::AppBundle { .. } => Some("dmg"),
            Format::HeadlessTar => Some("headless"),
        }
    }

    pub(super) fn detect() -> std::result::Result<Self, DetectError> {
        if !matches!(env::consts::ARCH, "x86_64" | "aarch64") {
            return Err(anyhow::anyhow!("当前架构需手动安装").into());
        }
        let exe = fs::canonicalize(env::current_exe()?).or_else(|_| env::current_exe())?;
        let format = match option_env!("PREEN_RELEASE_BUILD") {
            Some("headless") => Format::HeadlessTar,
            Some("1" | "macos" | "dmg") => {
                let app_path = resolve_enclosing_app_bundle(&exe).ok_or_else(|| {
                    anyhow::anyhow!(
                        "当前未在 macOS .app 应用包内运行，请将 Preen.app 拖入「应用程序」目录后再升级"
                    )
                })?;
                if app_path.starts_with("/Volumes/") {
                    return Err(anyhow::anyhow!(
                        "当前直接从只读磁盘映像（/Volumes）运行，请先将 Preen.app 拖入「应用程序」目录"
                    )
                    .into());
                }
                Format::AppBundle { app_path }
            }
            _ => return Err(DetectError::SourceBuild),
        };
        let meta = fs::symlink_metadata(&exe)?;
        if !meta.is_file() {
            return Err(anyhow::anyhow!("当前安装路径不是普通文件").into());
        }
        Ok(Self {
            format,
            exe_path: exe,
            identity: identity(&meta),
        })
    }

    fn check_identity(&self) -> Result<()> {
        let current = fs::symlink_metadata(&self.exe_path)?;
        ensure!(
            current.is_file() && identity(&current) == self.identity,
            "当前安装已被替换，请重新打开 Preen"
        );
        Ok(())
    }

    pub(super) fn install(&self, release: &Release, updater: &Updater) -> Result<()> {
        let lock = File::open(&self.exe_path).context("无法打开安装文件，请重新检查安装")?;
        lock.try_lock().context("此安装正在更新，请稍后重试")?;
        self.check_identity()?;
        verify_version(&self.exe_path, VERSION)?;

        let staging = tempfile::Builder::new()
            .prefix("preen-download-")
            .tempdir()?;
        let payload = staging.path().join(&release.filename);
        download_and_verify_release(release, updater, &payload)?;

        self.check_identity()?;
        updater.progress(UpdatePhase::Installing, release.size)?;

        match &self.format {
            Format::HeadlessTar => self.replace_headless_binary(release, &payload),
            Format::AppBundle { app_path } => {
                self.replace_app_bundle(release, &payload, app_path, staging.path())
            }
        }
    }

    fn replace_headless_binary(&self, release: &Release, payload: &Path) -> Result<()> {
        let dir = self.exe_path.parent().context("无法定位安装目录")?;
        let staging = tempfile::Builder::new()
            .prefix(".preen-update-")
            .tempdir_in(dir)
            .context("无法写入 Preen 安装目录")?;
        let mut executable = NamedTempFile::new_in(staging.path())?;
        let input = File::open(payload)?;
        release.extract_executable(input, executable.as_file_mut())?;
        let mode = fs::metadata(&self.exe_path)?.mode() & 0o777;
        executable
            .as_file()
            .set_permissions(Permissions::from_mode(mode))?;
        executable.as_file().sync_all()?;
        let executable = executable.into_temp_path();
        verify_version(executable.as_ref(), &release.version.to_string())?;
        self.check_identity()?;

        let mut backup_name = self
            .exe_path
            .file_name()
            .context("缺少安装文件名")?
            .to_owned();
        backup_name.push(".previous");
        let backup = staging.path().join("previous");
        fs::hard_link(&self.exe_path, &backup)
            .or_else(|_| fs::copy(&self.exe_path, &backup).map(|_| ()))
            .context("无法备份当前 Preen 文件")?;
        fs::rename(backup, dir.join(backup_name)).context("无法保存上一版 Preen")?;
        executable
            .persist(&self.exe_path)
            .context("无法替换 Preen 文件")?;
        Ok(())
    }

    fn replace_app_bundle(
        &self,
        release: &Release,
        dmg_payload: &Path,
        app_path: &Path,
        download_staging: &Path,
    ) -> Result<()> {
        let ver_str = release.version.to_string();
        let mount_point = download_staging.join("mnt");
        let mut mount_guard = DmgMountGuard::attach(dmg_payload, mount_point.clone())?;
        let mounted_app = mount_point.join("Preen.app");
        ensure!(mounted_app.is_dir(), "挂载的 DMG 映像中未找到 Preen.app");
        run_command_output(
            Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(mounted_app.join("Contents/Info.plist")),
        )
        .context("下载的 Preen.app 未通过 Info.plist 校验")?;
        run_command_output(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&mounted_app),
        )
        .context("下载的 Preen.app 未通过 macOS 代码签名校验")?;
        verify_version(&mounted_app.join("Contents/MacOS/preen"), &ver_str)?;

        let app_parent = app_path.parent().context("无法确定 Preen.app 所在父目录")?;

        // Safe writability check via atomic staging directory creation (zero unsafe FFI).
        if let Ok(parent_staging) = tempfile::Builder::new()
            .prefix(".preen-update-")
            .tempdir_in(app_parent)
        {
            let staged_app = parent_staging.path().join("Preen.app");
            run_command_output(
                Command::new("/usr/bin/ditto")
                    .arg(&mounted_app)
                    .arg(&staged_app),
            )
            .context("无法复制新版 Preen.app 应用包")?;
            let _ = Command::new("/usr/bin/xattr")
                .args(["-dr", "com.apple.quarantine"])
                .arg(&staged_app)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            mount_guard.detach_now();

            verify_version(&staged_app.join("Contents/MacOS/preen"), &ver_str)?;
            self.check_identity()?;

            let previous_app = parent_staging.path().join("Preen.app.previous");
            fs::rename(app_path, &previous_app).context("无法将当前 Preen.app 移至备份位置")?;
            if let Err(err) = fs::rename(&staged_app, app_path) {
                let _ = fs::rename(&previous_app, app_path);
                return Err(err).context("无法将新版 Preen.app 移动就位");
            }
            verify_version(&self.exe_path, &ver_str)?;
            return Ok(());
        }

        // Fallback when `/Applications` requires macOS Administrator authorization (`osascript`).
        let staged_app = download_staging.join("staged-app").join("Preen.app");
        if let Some(p) = staged_app.parent() {
            fs::create_dir_all(p)?;
        }
        run_command_output(
            Command::new("/usr/bin/ditto")
                .arg(&mounted_app)
                .arg(&staged_app),
        )
        .context("无法暂存新版 Preen.app 应用包")?;
        let _ = Command::new("/usr/bin/xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&staged_app)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        mount_guard.detach_now();

        verify_version(&staged_app.join("Contents/MacOS/preen"), &ver_str)?;
        self.check_identity()?;

        let backup_app = app_parent.join(format!(".Preen.app.previous.{}", std::process::id()));
        let apple_script = concat!(
            "on run argv\n",
            "  set srcApp to quoted form of (item 1 of argv)\n",
            "  set dstApp to quoted form of (item 2 of argv)\n",
            "  set bakApp to quoted form of (item 3 of argv)\n",
            "  set cmd to \"rm -rf \" & bakApp & \" && mv \" & dstApp & \" \" & bakApp & ",
            "\" && (ditto \" & srcApp & \" \" & dstApp & \" || (mv \" & bakApp & \" \" & dstApp & \" && exit 1)) && rm -rf \" & bakApp\n",
            "  do shell script cmd with administrator privileges\n",
            "end run"
        );
        let result = Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(apple_script)
            .arg(&staged_app)
            .arg(app_path)
            .arg(&backup_app)
            .stdin(Stdio::null())
            .output()
            .context("无法请求 macOS 管理员授权（osascript）")?;
        ensure!(
            result.status.success(),
            "macOS 应用升级已取消或失败：{}",
            String::from_utf8_lossy(&result.stderr)
                .trim()
                .chars()
                .take(512)
                .collect::<String>()
        );
        verify_version(&self.exe_path, &ver_str)?;
        let _ = io::stdout().flush();
        Ok(())
    }

    pub(super) fn apply_cli_post_install(&self) -> Result<bool> {
        Ok(false)
    }

    pub(super) fn restart(&self, version: &str) -> Result<()> {
        unix_restart_handoff(&self.exe_path, version)
    }
}
