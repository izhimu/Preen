use super::*;
use crate::platform::PreenPaths;
use std::{
    fs::{self, File},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::SystemTime,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PREEN_WIX_UPGRADE_CODE: &str = "{A4E71D92-5C8B-43F9-9B2E-7D6A4C1F8E35}";
const PREEN_WIX_EXE_COMPONENT_ID: &str = "{3C9E2B74-8D1A-46E0-A5F3-2B8C9D4E1A67}";
const MSI_COMPOUND_DOC_MAGIC: &[u8; 8] = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    PortableZip,
    HeadlessZip,
    Msi,
}

#[derive(Clone)]
struct StagedMsi {
    path: PathBuf,
    sha256: String,
    size: u64,
}

pub(super) struct Installation {
    format: Format,
    path: PathBuf,
    identity: (u64, Option<SystemTime>),
    staged_msi: Mutex<Option<StagedMsi>>,
}

fn file_identity(path: &Path) -> io::Result<(u64, Option<SystemTime>)> {
    let meta = fs::symlink_metadata(path)?;
    Ok((meta.len(), meta.modified().ok()))
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn same_windows_path(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca
            .to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy()),
        _ => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
    }
}

/// Queries Windows Installer (`msi.dll`) to determine whether `exe` is managed by Preen's MSI /
/// `Setup.exe` bundle (`preen.wxs`), distinguishing MSI installs cleanly from Portable ZIP copies.
#[allow(unsafe_code)]
pub(super) fn is_msi_managed_executable(exe: &Path) -> bool {
    const INSTALLSTATE_LOCAL: i32 = 3;
    const ERROR_SUCCESS: u32 = 0;

    #[link(name = "msi")]
    unsafe extern "system" {
        fn MsiLocateComponentW(
            sz_component: *const u16,
            lp_path_buf: *mut u16,
            pcch_buf: *mut u32,
        ) -> i32;
        fn MsiEnumRelatedProductsW(
            lp_upgrade_code: *const u16,
            dw_reserved: u32,
            i_product_index: u32,
            lp_product_buf: *mut u16,
        ) -> u32;
    }

    let comp_w = wide_null(PREEN_WIX_EXE_COMPONENT_ID);
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `comp_w` is null-terminated UTF-16 and `buf` has capacity `len` UTF-16 code units.
    let state = unsafe { MsiLocateComponentW(comp_w.as_ptr(), buf.as_mut_ptr(), &mut len) };
    if state == INSTALLSTATE_LOCAL && (len as usize) < buf.len() && len > 0 {
        let located = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        if same_windows_path(exe, &located) {
            return true;
        }
    }

    let upgrade_w = wide_null(PREEN_WIX_UPGRADE_CODE);
    let mut prod_buf = [0u16; 39];
    // SAFETY: `MsiEnumRelatedProductsW` requires a 39-wchar product GUID buffer (`{...}\0`).
    let has_msi_product = unsafe {
        MsiEnumRelatedProductsW(upgrade_w.as_ptr(), 0, 0, prod_buf.as_mut_ptr()) == ERROR_SUCCESS
    };
    if has_msi_product {
        for var in ["ProgramFiles", "ProgramW6432"] {
            if let Some(pf) = env::var_os(var).map(PathBuf::from)
                && same_windows_path(exe, &pf.join("Preen").join("preen.exe"))
            {
                return true;
            }
        }
    }
    false
}

fn verify_file_sha256(path: &Path, expected_size: u64, expected_sha256: &str) -> Result<()> {
    let mut f = File::open(path).context("无法打开暂存的 Windows MSI 安装包")?;
    let meta = f.metadata()?;
    ensure!(
        meta.is_file() && meta.len() == expected_size,
        "暂存的 Windows MSI 文件大小不匹配"
    );
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic)
        .context("无法读取 Windows MSI 文件头")?;
    ensure!(
        &magic == MSI_COMPOUND_DOC_MAGIC,
        "下载的文件不是有效的 Windows MSI 安装包"
    );
    let mut f = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    ensure!(
        format!("{:x}", digest.finalize()) == expected_sha256,
        "暂存的 Windows MSI SHA-256 校验失败"
    );
    Ok(())
}

fn updates_dir() -> Result<PathBuf> {
    Ok(PreenPaths::resolve()?.data_dir.join("updates"))
}

impl Installation {
    pub(super) const fn default_build_tag(&self) -> Option<&'static str> {
        match self.format {
            Format::PortableZip => Some("1"),
            Format::HeadlessZip => Some("headless"),
            Format::Msi => Some("msi"),
        }
    }

    pub(super) fn detect() -> std::result::Result<Self, DetectError> {
        if !matches!(env::consts::ARCH, "x86_64" | "aarch64") {
            return Err(anyhow::anyhow!("当前架构需手动安装").into());
        }
        let exe = env::current_exe()?;
        let format = match option_env!("PREEN_RELEASE_BUILD") {
            Some("headless") => Format::HeadlessZip,
            Some("msi") => Format::Msi,
            Some("1") => {
                if is_msi_managed_executable(&exe) {
                    Format::Msi
                } else {
                    Format::PortableZip
                }
            }
            _ => return Err(DetectError::SourceBuild),
        };
        let meta = fs::symlink_metadata(&exe)?;
        if !meta.is_file() {
            return Err(anyhow::anyhow!("当前安装路径不是普通文件").into());
        }
        Ok(Self {
            format,
            identity: file_identity(&exe)?,
            path: exe,
            staged_msi: Mutex::new(None),
        })
    }

    fn check_identity(&self) -> Result<()> {
        let current = file_identity(&self.path)
            .context("当前运行的 Windows 程序已被移动或替换，请重新打开 Preen")?;
        ensure!(
            current == self.identity,
            "当前安装已被替换，请重新打开 Preen"
        );
        Ok(())
    }

    fn acquire_update_lock(&self) -> Result<File> {
        let dir = updates_dir()?;
        fs::create_dir_all(&dir).context("无法创建 Windows 更新锁目录")?;
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(dir.join("update.lock"))
            .context("无法打开 Windows 更新锁文件")?;
        lock_file.try_lock().context("此安装正在更新，请稍后重试")?;
        Ok(lock_file)
    }

    pub(super) fn install(&self, release: &Release, updater: &Updater) -> Result<()> {
        let _lock = self.acquire_update_lock()?;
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
            Format::PortableZip | Format::HeadlessZip => {
                self.replace_portable_exe(release, &payload)
            }
            Format::Msi => self.stage_verified_msi(release, &payload),
        }
    }

    fn replace_portable_exe(&self, release: &Release, payload: &Path) -> Result<()> {
        let dir = self.path.parent().context("无法定位安装目录")?;
        let staging = tempfile::Builder::new()
            .prefix(".preen-update-")
            .tempdir_in(dir)
            .context("无法写入 Preen 安装目录")?;
        let staged_exe = staging.path().join("preen.exe");
        {
            let zip_file = File::open(payload)?;
            let mut out = File::create_new(&staged_exe)?;
            release.extract_zip_executable(zip_file, "preen.exe", &mut out)?;
            out.sync_all()?;
        }
        verify_version(&staged_exe, &release.version.to_string())?;
        self.check_identity()?;

        let base_name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("preen.exe");
        let mut backup = dir.join(format!("{base_name}.previous"));
        if backup.exists() && fs::remove_file(&backup).is_err() {
            backup = dir.join(format!("{base_name}.previous.{}", std::process::id()));
            let _ = fs::remove_file(&backup);
        }
        // Windows permits renaming an active `.exe` on the same volume so the verified update can
        // take its path immediately without waiting for process teardown.
        fs::rename(&self.path, &backup).context("无法将当前 preen.exe 重命名为备份文件")?;
        if let Err(err) = fs::rename(&staged_exe, &self.path) {
            let _ = fs::rename(&backup, &self.path);
            return Err(err).context("无法将新版 preen.exe 移动就位");
        }
        verify_version(&self.path, &release.version.to_string())?;
        Ok(())
    }

    fn stage_verified_msi(&self, release: &Release, payload: &Path) -> Result<()> {
        verify_file_sha256(payload, release.size, &release.sha256)?;
        let dir = updates_dir()?;
        fs::create_dir_all(&dir).context("无法创建 Windows MSI 暂存目录")?;
        let dest = dir.join(&release.filename);
        let tmp_dest = dir.join(format!("{}.part.{}", release.filename, std::process::id()));
        let _ = fs::remove_file(&tmp_dest);
        fs::copy(payload, &tmp_dest).context("无法复制已验证的 MSI 安装包")?;
        let _ = fs::remove_file(&dest);
        fs::rename(&tmp_dest, &dest).context("无法落盘已验证的 MSI 安装包")?;
        verify_file_sha256(&dest, release.size, &release.sha256)?;
        *self.staged_msi.lock().unwrap() = Some(StagedMsi {
            path: dest,
            sha256: release.sha256.clone(),
            size: release.size,
        });
        Ok(())
    }

    fn spawn_post_exit_msi_helper(&self, relaunch_gui: bool) -> Result<()> {
        let staged = self
            .staged_msi
            .lock()
            .unwrap()
            .clone()
            .context("缺少暂存的 Windows MSI 安装包")?;
        verify_file_sha256(&staged.path, staged.size, &staged.sha256)?;
        let script = concat!(
            "$ErrorActionPreference = 'SilentlyContinue'; ",
            "$oldPid = [int]$env:PREEN_OLD_PID; ",
            "$msiPath = $env:PREEN_MSI_PATH; ",
            "$exePath = $env:PREEN_EXE_PATH; ",
            "$relaunch = $env:PREEN_RELAUNCH_GUI; ",
            "Remove-Item Env:PREEN_OLD_PID, Env:PREEN_MSI_PATH, Env:PREEN_EXE_PATH, Env:PREEN_RELAUNCH_GUI -ErrorAction SilentlyContinue; ",
            "Wait-Process -Id $oldPid -Timeout 25; ",
            "$msiArgs = '/i \"' + $msiPath + '\" /passive /norestart'; ",
            "Start-Process -FilePath 'msiexec.exe' -ArgumentList $msiArgs -Wait; ",
            "Remove-Item -LiteralPath $msiPath -Force; ",
            "if ($relaunch -eq '1' -and (Test-Path -LiteralPath $exePath)) { Start-Process -FilePath $exePath }"
        );
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .env("PREEN_OLD_PID", std::process::id().to_string())
            .env("PREEN_MSI_PATH", &staged.path)
            .env("PREEN_EXE_PATH", &self.path)
            .env("PREEN_RELAUNCH_GUI", if relaunch_gui { "1" } else { "0" })
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("无法启动 Windows MSI 退出后升级助手")?;
        Ok(())
    }

    pub(super) fn apply_cli_post_install(&self) -> Result<bool> {
        if self.format != Format::Msi {
            return Ok(false);
        }
        self.spawn_post_exit_msi_helper(false)?;
        Ok(true)
    }

    pub(super) fn restart(&self, version: &str) -> Result<()> {
        match self.format {
            Format::PortableZip | Format::HeadlessZip => {
                verify_version(&self.path, version)?;
                Command::new(&self.path)
                    .arg("--after-update-pid")
                    .arg(std::process::id().to_string())
                    .creation_flags(CREATE_NO_WINDOW)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .context("无法启动新版 Preen 桌面进程")?;
                Ok(())
            }
            Format::Msi => self.spawn_post_exit_msi_helper(true),
        }
    }
}
