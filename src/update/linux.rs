use super::*;
use std::{
    fs::{self, File, Metadata, Permissions},
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Tar,
    HeadlessTar,
    AppImage,
    Deb,
    Rpm,
}

pub(super) struct Installation {
    format: Format,
    path: PathBuf,
    identity: (u64, u64),
}

fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn resolve_executable_path() -> Result<PathBuf> {
    if let Some(appimage) = env::var_os("APPIMAGE").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(appimage);
        if p.is_absolute() {
            return Ok(p);
        }
    }
    Ok(env::current_exe()?)
}

impl Installation {
    #[cfg(test)]
    pub(super) fn portable_fixture(path: &Path) -> Result<Self> {
        let meta = fs::symlink_metadata(path)?;
        ensure!(meta.is_file(), "当前安装路径不是普通文件");
        Ok(Self {
            format: Format::Tar,
            path: path.to_path_buf(),
            identity: identity(&meta),
        })
    }

    pub(super) const fn default_build_tag(&self) -> Option<&'static str> {
        match self.format {
            Format::Tar => Some("1"),
            Format::HeadlessTar => Some("headless"),
            Format::AppImage => Some("appimage"),
            Format::Deb => Some("deb"),
            Format::Rpm => Some("rpm"),
        }
    }

    pub(super) fn detect() -> std::result::Result<Self, DetectError> {
        if !matches!(env::consts::ARCH, "x86_64" | "aarch64") {
            return Err(anyhow::anyhow!("当前架构需手动安装").into());
        }
        let exe = env::current_exe()?;
        let (format, path) = match option_env!("PREEN_RELEASE_BUILD") {
            Some("1") => (Format::Tar, exe),
            Some("headless") => (Format::HeadlessTar, exe),
            Some("appimage") => {
                let path = resolve_executable_path()?;
                if path == exe {
                    return Err(anyhow::anyhow!("请从原始 AppImage 文件启动").into());
                }
                (Format::AppImage, path)
            }
            Some(build @ ("deb" | "rpm")) => {
                if exe != Path::new("/usr/bin/preen") {
                    return Err(anyhow::anyhow!("当前文件不在软件包的安装路径").into());
                }
                if !Path::new("/usr/bin/pkexec").is_file() {
                    return Err(anyhow::anyhow!("需要安装 polkit 的 pkexec").into());
                }
                let format = if build == "deb" {
                    Format::Deb
                } else {
                    Format::Rpm
                };
                if !Path::new(format.manager()).is_file() {
                    return Err(anyhow::anyhow!("缺少安装所需的系统软件包管理器").into());
                }
                format.verify_owner(&exe)?;
                (format, exe)
            }
            _ => return Err(DetectError::SourceBuild),
        };
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() {
            return Err(anyhow::anyhow!("当前安装路径不是普通文件").into());
        }
        if format != Format::AppImage
            && identity(&meta) != identity(&fs::metadata("/proc/self/exe")?)
        {
            return Err(anyhow::anyhow!("当前安装已被替换，请重新打开 Preen").into());
        }
        Ok(Self {
            format,
            path,
            identity: identity(&meta),
        })
    }

    pub(super) fn install(&self, release: &Release, updater: &Updater) -> Result<()> {
        let lock = File::open(&self.path).context("无法打开安装文件，请重新检查安装")?;
        lock.try_lock().context("此安装正在更新，请稍后重试")?;
        self.check_identity()?;
        verify_version(&self.path, VERSION)?;
        let staging = tempfile::Builder::new()
            .prefix("preen-download-")
            .tempdir()?;
        let payload = staging.path().join(&release.filename);
        download_and_verify_release(release, updater, &payload)?;
        self.check_identity()?;
        updater.progress(UpdatePhase::Installing, release.size)?;
        match self.format {
            Format::Tar | Format::HeadlessTar | Format::AppImage => self.replace(release, &payload),
            format => {
                format.verify_owner(&self.path)?;
                format.verify_package(&payload, &release.version)?;
                format.install_package(&payload)?;
                verify_version(&self.path, &release.version.to_string())
            }
        }
    }

    fn check_identity(&self) -> Result<()> {
        let current = fs::symlink_metadata(&self.path)?;
        ensure!(
            current.is_file() && identity(&current) == self.identity,
            "当前安装已被替换，请重新打开 Preen"
        );
        Ok(())
    }

    pub(super) fn replace(&self, release: &Release, payload: &Path) -> Result<()> {
        let dir = self.path.parent().context("无法定位安装目录")?;
        let staging = tempfile::Builder::new()
            .prefix(".preen-update-")
            .tempdir_in(dir)
            .context("无法写入 Preen 安装目录")?;
        let mut executable = NamedTempFile::new_in(staging.path())?;
        let mut input = File::open(payload)?;
        if matches!(self.format, Format::Tar | Format::HeadlessTar) {
            release.extract_executable(input, executable.as_file_mut())?;
        } else {
            io::copy(&mut input, executable.as_file_mut())?;
        }
        let mode = fs::metadata(&self.path)?.mode() & 0o777;
        executable
            .as_file()
            .set_permissions(Permissions::from_mode(mode))?;
        executable.as_file().sync_all()?;
        // 显式关闭可写文件句柄后再启动验证，避免自身句柄或并行 fork 继承导致 ETXTBSY。
        let (file, executable) = executable.into_parts();
        drop(file);
        verify_version(executable.as_ref(), &release.version.to_string())?;
        self.check_identity()?;
        let mut backup_name = self.path.file_name().context("缺少安装文件名")?.to_owned();
        backup_name.push(".previous");
        let backup = staging.path().join("previous");
        fs::hard_link(&self.path, &backup)
            .or_else(|_| fs::copy(&self.path, &backup).map(|_| ()))
            .context("无法备份当前 Preen 文件")?;
        fs::rename(backup, dir.join(backup_name)).context("无法保存上一版 Preen")?;
        executable
            .persist(&self.path)
            .context("无法替换 Preen 文件")?;
        Ok(())
    }

    pub(super) fn apply_cli_post_install(&self) -> Result<bool> {
        Ok(false)
    }

    pub(super) fn restart(&self, version: &str) -> Result<()> {
        unix_restart_handoff(&self.path, version)
    }
}

impl Format {
    fn manager(self) -> &'static str {
        match self {
            Self::Deb => "/usr/bin/apt-get",
            Self::Rpm => "/usr/bin/dnf",
            _ => unreachable!(),
        }
    }

    fn verify_owner(self, path: &Path) -> Result<()> {
        match self {
            Self::Deb => {
                let owner =
                    run_command_output(Command::new("/usr/bin/dpkg-query").arg("-S").arg(path))?;
                ensure!(owner == "preen: /usr/bin/preen", "当前文件不属于 Preen DEB");
                let state = run_command_output(Command::new("/usr/bin/dpkg-query").args([
                    "-W",
                    "-f=${Status} ${Version} ${Architecture}",
                    "preen",
                ]))?;
                ensure!(
                    state == format!("install ok installed {VERSION} {}", deb_arch()),
                    "DEB 安装状态、版本或架构不匹配"
                );
            }
            Self::Rpm => {
                let owner = run_command_output(
                    Command::new("/usr/bin/rpm")
                        .args(["-qf", "--qf", "%{NAME} %{VERSION} %{ARCH}"])
                        .arg(path),
                )?;
                ensure!(
                    owner == format!("preen {VERSION} {}", env::consts::ARCH),
                    "RPM 安装状态、版本或架构不匹配"
                );
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn verify_package(self, path: &Path, version: &Version) -> Result<()> {
        match self {
            Self::Deb => {
                let info = run_command_output(
                    Command::new("/usr/bin/dpkg-deb")
                        .arg("--show")
                        .arg("--showformat=${Package} ${Version} ${Architecture}")
                        .arg(path),
                )?;
                ensure!(
                    info == format!("preen {version} {}", deb_arch()),
                    "DEB 包身份不匹配"
                );
            }
            Self::Rpm => {
                let info = run_command_output(
                    Command::new("/usr/bin/rpm")
                        .args(["-qp", "--qf", "%{NAME} %{VERSION} %{ARCH}"])
                        .arg(path),
                )?;
                ensure!(
                    info == format!("preen {version} {}", env::consts::ARCH),
                    "RPM 包身份不匹配"
                );
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    fn install_package(self, payload: &Path) -> Result<()> {
        let mut command = Command::new("/usr/bin/pkexec");
        command.args(["--disable-internal-agent", self.manager()]);
        match self {
            Self::Deb => command.args([
                "-y",
                "--no-remove",
                "--only-upgrade",
                "--no-install-recommends",
                "install",
            ]),
            Self::Rpm => command.args(["-y", "upgrade"]),
            _ => unreachable!(),
        };
        let result = command
            .arg(payload)
            .stdin(Stdio::null())
            .output()
            .context("无法启动系统安装授权")?;
        ensure!(
            !matches!(result.status.code(), Some(126 | 127)),
            "系统安装授权已取消、被拒绝或不可用"
        );
        ensure!(
            result.status.success(),
            "系统软件包安装失败（{}）：{}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
                .trim()
                .chars()
                .take(1024)
                .collect::<String>()
        );
        Ok(())
    }
}

fn deb_arch() -> &'static str {
    match env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => "unsupported",
    }
}
