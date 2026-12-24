//! Online release discovery, SHA-256 cryptographic verification, and atomic in-place self-update
//! across Linux (`tar.gz`, `headless.tar.gz`, `AppImage`, `DEB`, `RPM`), macOS (`DMG` `.app` bundle
//! and `headless.tar.gz`), and Windows (`portable.zip`, `headless.zip`, and WiX `MSI`),
//! backed by `izhimu/Preen` GitHub Releases.

#[cfg(any(windows, test))]
use std::io::{Seek, SeekFrom};
#[cfg(any(target_os = "macos", test))]
use std::path::PathBuf;
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
#[cfg(any(windows, test))]
use flate2::read::DeflateDecoder;
#[cfg(any(unix, test))]
use flate2::read::GzDecoder;
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const RELEASES_PAGE: &str = "https://github.com/izhimu/Preen/releases";
const LATEST_RELEASE: &str = "https://api.github.com/repos/izhimu/Preen/releases/latest";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_METADATA: u64 = 1024 * 1024;
const MAX_DOWNLOAD: u64 = 128 * 1024 * 1024;
pub(super) const MAX_EXECUTABLE: u64 = 256 * 1024 * 1024;

pub(super) enum DetectError {
    SourceBuild,
    Invalid(anyhow::Error),
}

impl From<anyhow::Error> for DetectError {
    fn from(value: anyhow::Error) -> Self {
        Self::Invalid(value)
    }
}

impl From<io::Error> for DetectError {
    fn from(value: io::Error) -> Self {
        Self::Invalid(value.into())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Check {
    NoRelease,
    Current,
    Unavailable(Version),
    Available(Release),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Release {
    pub version: Version,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
}

impl GitHubRelease {
    fn select(self, current: &Version, os: &str, arch: &str, build: Option<&str>) -> Result<Check> {
        if self.draft || self.prerelease {
            return Ok(Check::NoRelease);
        }
        let version = self
            .tag_name
            .strip_prefix('v')
            .and_then(|tag| Version::parse(tag).ok())
            .filter(|version| version.pre.is_empty() && version.build.is_empty())
            .context("GitHub 正式发行版标签须使用 v主版本.次版本.修订号")?;
        if version.cmp_precedence(current).is_le() {
            return Ok(Check::Current);
        }

        if !matches!(arch, "x86_64" | "aarch64") {
            return Ok(Check::Unavailable(version));
        }
        let package = format!("preen-{version}-{os}-{arch}");
        let filename = match (os, build) {
            ("linux", Some("deb")) => {
                let deb_arch = match arch {
                    "x86_64" => "amd64",
                    "aarch64" => "arm64",
                    _ => return Ok(Check::Unavailable(version)),
                };
                format!("preen_{version}_{deb_arch}.deb")
            }
            ("linux", Some("rpm")) => format!("{package}.rpm"),
            ("linux", Some("appimage")) => format!("{package}.AppImage"),
            ("linux", Some("headless")) => format!("{package}-headless.tar.gz"),
            ("linux", Some("1")) => format!("{package}.tar.gz"),
            ("macos", Some("headless")) => format!("{package}-headless.tar.gz"),
            ("macos", _) => format!("{package}.dmg"),
            ("windows", Some("headless")) if arch == "x86_64" => {
                format!("{package}-headless.zip")
            }
            ("windows", Some("msi")) if arch == "x86_64" => format!("{package}.msi"),
            ("windows", _) if arch == "x86_64" => format!("{package}-portable.zip"),
            _ => return Ok(Check::Unavailable(version)),
        };
        let Some(asset) = self.assets.into_iter().find(|asset| asset.name == filename) else {
            return Ok(Check::Unavailable(version));
        };
        let Some(digest) = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
        else {
            return Ok(Check::Unavailable(version));
        };
        if asset.state != "uploaded"
            || asset.size == 0
            || asset.size > MAX_DOWNLOAD
            || digest.len() != 64
            || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Ok(Check::Unavailable(version));
        }
        Ok(Check::Available(Release {
            version,
            filename,
            size: asset.size,
            sha256: digest.to_ascii_lowercase(),
        }))
    }
}

pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("Preen/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() < 5
                && attempt.url().scheme() == "https"
                && attempt.url().port().is_none()
                && matches!(
                    attempt.url().host_str(),
                    Some(
                        "api.github.com"
                            | "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.follow()
            } else {
                attempt.error("GitHub 发行请求重定向无效")
            }
        }))
        .build()?)
}

pub(super) fn effective_host_build_tag() -> Option<&'static str> {
    let raw = option_env!("PREEN_RELEASE_BUILD");
    #[cfg(windows)]
    if raw == Some("1")
        && let Ok(exe) = env::current_exe()
        && windows::is_msi_managed_executable(&exe)
    {
        return Some("msi");
    }
    raw
}

pub fn check() -> Result<Check> {
    check_for_build(effective_host_build_tag())
}

pub(super) fn check_for_build(target_build: Option<&str>) -> Result<Check> {
    check_at(&client()?, LATEST_RELEASE, target_build)
}

fn check_at(client: &Client, endpoint: &str, target_build: Option<&str>) -> Result<Check> {
    let response = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .timeout(Duration::from_secs(20))
        .send()
        .context("无法连接 GitHub Releases")?;
    match response.status() {
        StatusCode::NOT_FOUND => return Ok(Check::NoRelease),
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
            bail!("GitHub 暂时限制了更新查询，请稍后重试")
        }
        StatusCode::OK => {}
        status => bail!("GitHub 更新查询返回 HTTP {status}"),
    }
    let mut body = Vec::new();
    response
        .take(MAX_METADATA + 1)
        .read_to_end(&mut body)
        .context("读取 GitHub 发行信息失败")?;
    ensure!(body.len() as u64 <= MAX_METADATA, "GitHub 发行信息过大");
    let release: GitHubRelease =
        serde_json::from_slice(&body).context("GitHub 发行信息无法解析")?;
    release.select(
        &Version::parse(VERSION)?,
        env::consts::OS,
        env::consts::ARCH,
        target_build,
    )
}

const TEXT_BUSY_MAX_RETRIES: u32 = 5;

fn is_text_file_busy(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(libc::ETXTBSY)
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        false
    }
}

/// 多线程并行 fork 的子进程在 exec 前可能继承其他线程临时二进制的写句柄，导致短暂 ETXTBSY。
fn retry_on_text_busy<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for retry in 0..TEXT_BUSY_MAX_RETRIES {
        match attempt() {
            Err(error) if is_text_file_busy(&error) => {
                std::thread::sleep(Duration::from_millis(2 << retry));
            }
            result => return result,
        }
    }
    attempt()
}

pub(super) fn run_command_output(command: &mut Command) -> Result<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let result = retry_on_text_busy(|| command.stdin(Stdio::null()).output())
        .with_context(|| format!("无法运行 {}", command.get_program().to_string_lossy()))?;
    ensure!(
        result.status.success(),
        "{} {}：{}",
        command.get_program().to_string_lossy(),
        result.status,
        String::from_utf8_lossy(&result.stderr)
            .trim()
            .chars()
            .take(1024)
            .collect::<String>()
    );
    Ok(String::from_utf8(result.stdout)?.trim_end().to_owned())
}

pub(super) fn verify_version(path: &Path, version: &str) -> Result<()> {
    ensure!(
        run_command_output(Command::new(path).arg("--version"))? == format!("Preen {version}"),
        "Preen 无法运行或版本与发行标签不一致"
    );
    Ok(())
}

pub(super) fn download_and_verify_release(
    release: &Release,
    updater: &Updater,
    payload: &Path,
) -> Result<()> {
    let mut file = File::create_new(payload)?;
    let url = format!(
        "{RELEASES_PAGE}/download/v{}/{}",
        release.version, release.filename
    );
    let response = client()?
        .get(url)
        .timeout(Duration::from_secs(180))
        .send()
        .map_err(reqwest::Error::without_url)
        .context("无法下载 GitHub 发行包")?;
    ensure!(
        response.status() == StatusCode::OK,
        "GitHub 下载返回 HTTP {}",
        response.status()
    );
    release.verify_download(response, &mut file, |phase, bytes| {
        updater.progress(phase, bytes)
    })?;
    file.sync_all()?;
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn resolve_enclosing_app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name().and_then(|s| s.to_str()) != Some("MacOS") {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name().and_then(|s| s.to_str()) != Some("Contents") {
        return None;
    }
    if !contents_dir.join("Info.plist").is_file() {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    let is_app = app_dir
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("app"));
    is_app.then(|| app_dir.to_path_buf())
}

#[cfg(any(windows, test))]
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[cfg(any(windows, test))]
struct Crc32Hasher(u32);

#[cfg(any(windows, test))]
impl Crc32Hasher {
    const fn new() -> Self {
        Self(0xFFFF_FFFF)
    }

    fn update(&mut self, bytes: &[u8]) {
        let mut crc = self.0;
        for &b in bytes {
            let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
            crc = (crc >> 8) ^ CRC32_TABLE[idx];
        }
        self.0 = crc;
    }

    const fn finalize(self) -> u32 {
        !self.0
    }
}

impl Release {
    pub(super) fn verify_download(
        &self,
        source: impl Read,
        file: &mut File,
        mut progress: impl FnMut(UpdatePhase, u64) -> Result<()>,
    ) -> Result<()> {
        let mut source = source.take(self.size + 1);
        let mut digest = Sha256::new();
        let mut bytes = 0;
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = source.read(&mut buffer).context("读取发行包失败")?;
            if count == 0 {
                break;
            }
            bytes += count as u64;
            ensure!(bytes <= self.size, "发行包超过 GitHub 记录的大小");
            progress(UpdatePhase::Downloading, bytes)?;
            digest.update(&buffer[..count]);
            file.write_all(&buffer[..count])?;
        }
        progress(UpdatePhase::Verifying, bytes)?;
        ensure!(bytes == self.size, "发行包大小与 GitHub 记录不一致");
        ensure!(
            format!("{:x}", digest.finalize()) == self.sha256,
            "发行包 SHA-256 校验失败"
        );
        Ok(())
    }

    #[cfg(any(unix, test))]
    pub(super) fn extract_executable(&self, archive: impl Read, output: &mut File) -> Result<()> {
        let package = self
            .filename
            .strip_suffix(".tar.gz")
            .context("不是便携发行包")?;
        let expected = format!("{package}/preen");
        let mut archive =
            tar::Archive::new(GzDecoder::new(archive).take(MAX_EXECUTABLE + 1024 * 1024));
        let mut found = false;
        for entry in archive.entries()?.raw(true) {
            let mut entry = entry?;
            if entry.path_bytes().as_ref() != expected.as_bytes() {
                continue;
            }
            ensure!(
                !found && entry.header().entry_type().is_file(),
                "发行包中的 Preen 文件无效"
            );
            let size = entry.size();
            ensure!(
                (1..=MAX_EXECUTABLE).contains(&size),
                "发行包中的 Preen 文件大小无效"
            );
            ensure!(
                io::copy(&mut entry, output)? == size,
                "发行包中的 Preen 文件不完整"
            );
            found = true;
        }
        ensure!(found, "发行包缺少 Preen 可执行文件");
        Ok(())
    }

    /// Extracts a single named executable (e.g. `preen.exe`) from a SHA-256-verified `.zip` archive
    /// by reading the authoritative Central Directory (supporting Store & Deflate + bit-3 streaming
    /// data descriptors), enforcing size bounds and IEEE CRC-32 integrity without touching arbitrary paths.
    #[cfg(any(windows, test))]
    pub(super) fn extract_zip_executable<R: Read + Seek>(
        &self,
        mut archive: R,
        binary_name: &str,
        output: &mut File,
    ) -> Result<()> {
        let package_stem = self
            .filename
            .strip_suffix(".zip")
            .context("不是有效的 ZIP 发行包")?;
        let nested_expected = format!("{package_stem}/{binary_name}");

        let file_len = archive.seek(SeekFrom::End(0))?;
        ensure!(
            (22..=MAX_DOWNLOAD).contains(&file_len),
            "ZIP 发行包大小无效"
        );

        let tail_len = file_len.min(22 + 65_535) as usize;
        archive.seek(SeekFrom::Start(file_len - tail_len as u64))?;
        let mut tail = vec![0u8; tail_len];
        archive.read_exact(&mut tail)?;

        let mut eocd_pos = None;
        for pos in (0..=tail_len - 22).rev() {
            if tail[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06] {
                let comment_len = u16::from_le_bytes([tail[pos + 20], tail[pos + 21]]) as usize;
                if pos + 22 + comment_len == tail_len {
                    eocd_pos = Some(pos);
                    break;
                }
            }
        }
        let pos = eocd_pos.context("无效的 ZIP 发行包：缺少中央目录结束记录")?;
        let eocd = &tail[pos..pos + 22];
        let total_entries_u16 = u16::from_le_bytes([eocd[10], eocd[11]]);
        let cd_size_u32 = u32::from_le_bytes([eocd[12], eocd[13], eocd[14], eocd[15]]);
        let cd_offset_u32 = u32::from_le_bytes([eocd[16], eocd[17], eocd[18], eocd[19]]);
        ensure!(
            total_entries_u16 != u16::MAX && cd_size_u32 != u32::MAX && cd_offset_u32 != u32::MAX,
            "不支持 ZIP64 扩展归档格式"
        );
        let total_entries = total_entries_u16 as usize;
        let cd_size = cd_size_u32 as u64;
        let cd_offset = cd_offset_u32 as u64;
        ensure!(
            cd_size <= 16 * 1024 * 1024 && cd_offset.saturating_add(cd_size) <= file_len,
            "ZIP 中央目录偏移或大小越界"
        );

        archive.seek(SeekFrom::Start(cd_offset))?;
        let mut cd = vec![0u8; cd_size as usize];
        archive.read_exact(&mut cd)?;

        struct ZipEntryMeta {
            method: u16,
            crc32: u32,
            comp_size: u64,
            uncomp_size: u64,
            local_offset: u64,
        }

        let mut matched: Option<ZipEntryMeta> = None;
        let mut cursor = 0usize;
        for _ in 0..total_entries {
            ensure!(
                cursor + 46 <= cd.len() && cd[cursor..cursor + 4] == [0x50, 0x4b, 0x01, 0x02],
                "损坏的 ZIP 中央目录条目头"
            );
            let flags = u16::from_le_bytes([cd[cursor + 8], cd[cursor + 9]]);
            let method = u16::from_le_bytes([cd[cursor + 10], cd[cursor + 11]]);
            let crc32 = u32::from_le_bytes([
                cd[cursor + 16],
                cd[cursor + 17],
                cd[cursor + 18],
                cd[cursor + 19],
            ]);
            let comp_size_u32 = u32::from_le_bytes([
                cd[cursor + 20],
                cd[cursor + 21],
                cd[cursor + 22],
                cd[cursor + 23],
            ]);
            let uncomp_size_u32 = u32::from_le_bytes([
                cd[cursor + 24],
                cd[cursor + 25],
                cd[cursor + 26],
                cd[cursor + 27],
            ]);
            let name_len = u16::from_le_bytes([cd[cursor + 28], cd[cursor + 29]]) as usize;
            let extra_len = u16::from_le_bytes([cd[cursor + 30], cd[cursor + 31]]) as usize;
            let comment_len = u16::from_le_bytes([cd[cursor + 32], cd[cursor + 33]]) as usize;
            let local_offset_u32 = u32::from_le_bytes([
                cd[cursor + 42],
                cd[cursor + 43],
                cd[cursor + 44],
                cd[cursor + 45],
            ]);

            let name_end = cursor
                .checked_add(46)
                .and_then(|n| n.checked_add(name_len))
                .context("ZIP 条目文件名长度溢出")?;
            let next_cursor = name_end
                .checked_add(extra_len)
                .and_then(|n| n.checked_add(comment_len))
                .context("ZIP 条目元数据长度溢出")?;
            ensure!(next_cursor <= cd.len(), "ZIP 中央目录被截断");

            if let Ok(raw_name) = std::str::from_utf8(&cd[cursor + 46..name_end]) {
                let normalized = raw_name.replace('\\', "/");
                if normalized.eq_ignore_ascii_case(binary_name)
                    || normalized.eq_ignore_ascii_case(&nested_expected)
                {
                    ensure!(matched.is_none(), "ZIP 发行包中存在重复的可执行文件条目");
                    ensure!((flags & 0x0001) == 0, "不支持加密的 ZIP 条目");
                    ensure!(matches!(method, 0 | 8), "不支持的 ZIP 压缩算法");
                    ensure!(
                        comp_size_u32 != u32::MAX
                            && uncomp_size_u32 != u32::MAX
                            && local_offset_u32 != u32::MAX,
                        "不支持 ZIP64 扩展条目"
                    );
                    let comp_size = comp_size_u32 as u64;
                    let uncomp_size = uncomp_size_u32 as u64;
                    let local_offset = local_offset_u32 as u64;
                    ensure!(
                        (1..=MAX_EXECUTABLE).contains(&uncomp_size),
                        "ZIP 发行包中的 Preen 文件大小无效"
                    );
                    matched = Some(ZipEntryMeta {
                        method,
                        crc32,
                        comp_size,
                        uncomp_size,
                        local_offset,
                    });
                }
            }
            cursor = next_cursor;
        }

        let entry = matched.context("ZIP 发行包缺少 Preen 可执行文件")?;

        ensure!(
            entry.local_offset.saturating_add(30) <= file_len,
            "ZIP 本地文件头偏移无效"
        );
        archive.seek(SeekFrom::Start(entry.local_offset))?;
        let mut lfh = [0u8; 30];
        archive.read_exact(&mut lfh)?;
        ensure!(
            lfh[0..4] == [0x50, 0x4b, 0x03, 0x04],
            "损坏的 ZIP 本地文件头签名"
        );
        let lfh_name_len = u16::from_le_bytes([lfh[26], lfh[27]]) as u64;
        let lfh_extra_len = u16::from_le_bytes([lfh[28], lfh[29]]) as u64;
        let data_offset = entry
            .local_offset
            .saturating_add(30)
            .saturating_add(lfh_name_len)
            .saturating_add(lfh_extra_len);
        ensure!(
            data_offset.saturating_add(entry.comp_size) <= file_len,
            "ZIP 压缩数据流被截断"
        );

        archive.seek(SeekFrom::Start(data_offset))?;
        let limited = archive.take(entry.comp_size);
        let mut reader: Box<dyn Read> = match entry.method {
            0 => Box::new(limited),
            8 => Box::new(DeflateDecoder::new(limited)),
            _ => unreachable!(),
        };

        let mut hasher = Crc32Hasher::new();
        let mut total_written = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf).context("解压 ZIP 发行包失败")?;
            if n == 0 {
                break;
            }
            total_written = total_written.saturating_add(n as u64);
            ensure!(
                total_written <= entry.uncomp_size,
                "ZIP 解压数据超过声明大小"
            );
            hasher.update(&buf[..n]);
            output.write_all(&buf[..n])?;
        }
        ensure!(total_written == entry.uncomp_size, "ZIP 解压数据不完整");
        ensure!(
            hasher.finalize() == entry.crc32,
            "ZIP 发行包 CRC-32 完整性校验失败"
        );
        Ok(())
    }
}

#[cfg(unix)]
pub(super) fn unix_restart_handoff(path: &Path, version: &str) -> Result<()> {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    use std::sync::Mutex;

    // Keep the writer alive through GPUI view teardown until actual process exit.
    static HANDOFF: Mutex<Option<UnixStream>> = Mutex::new(None);
    let mut handoff = HANDOFF.lock().unwrap();
    ensure!(handoff.is_none(), "已安排重启");
    verify_version(path, version)?;
    let (mut parent, child) = UnixStream::pair()?;
    parent.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut process = retry_on_text_busy(|| {
        Command::new(path)
            .arg("--after-update")
            .stdin(Stdio::from(OwnedFd::from(child.try_clone()?)))
            .spawn()
    })
    .context("无法启动新版桌面")?;
    drop(child);
    let mut ready = [0; 1];
    let handshake = parent
        .read_exact(&mut ready)
        .context("新版桌面未确认启动")
        .and_then(|()| {
            ensure!(ready == [1], "新版桌面重启握手失败");
            Ok(())
        });
    if let Err(error) = handshake {
        drop(parent);
        let _ = process.kill();
        let _ = process.wait();
        return Err(error);
    }
    parent.write_all(&[1])?;
    *handoff = Some(parent);
    Ok(())
}

/// Blocks the newly spawned desktop process until the previous desktop process commits restart
/// and closes its socket on exit (releasing single-instance locks and tray ownership).
#[cfg(unix)]
pub fn wait_for_old_desktop() -> Result<()> {
    use std::os::{fd::AsFd, unix::net::UnixStream};

    let mut parent = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    parent.write_all(&[1])?;
    let mut commit = [0; 1];
    parent.read_exact(&mut commit)?;
    ensure!(commit == [1], "重启未确认");
    ensure!(parent.read(&mut commit)? == 0, "重启握手无效");
    Ok(())
}

/// On Windows, waits for the old Preen desktop PID to release its single-instance lock and tray icon.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn wait_for_old_process_pid(old_pid: u32) {
    if old_pid == 0 || old_pid == std::process::id() {
        return;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    unsafe extern "system" {
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut core::ffi::c_void;
        fn WaitForSingleObject(h_handle: *mut core::ffi::c_void, dw_milliseconds: u32) -> u32;
        fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
    }
    // SAFETY: `OpenProcess(SYNCHRONIZE)` returns NULL if `old_pid` has already exited; valid handles
    // are waited on with a bounded 20s timeout and closed immediately via `CloseHandle`.
    unsafe {
        let handle = OpenProcess(SYNCHRONIZE, 0, old_pid);
        if !handle.is_null() {
            let _ = WaitForSingleObject(handle, 20_000);
            let _ = CloseHandle(handle);
        }
    }
    std::thread::sleep(Duration::from_millis(120));
}

/// Best-effort startup cleanup of PID-suffixed fallback `.previous.<pid>` files left behind by
/// prior Windows portable in-place updates once the older process has exited.
#[cfg(windows)]
pub fn cleanup_stale_windows_backups() {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let (Some(dir), Some(base_name)) = (exe.parent(), exe.file_name().and_then(|n| n.to_str()))
    else {
        return;
    };
    let pid_prefix = format!("{base_name}.previous.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&pid_prefix))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

mod controller;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

pub use controller::{UpdatePhase, UpdateSnapshot, Updater};

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Cursor;

    type TestZipEntry<'a> = (&'a str, &'a [u8], u16, u16, Option<u32>);

    fn build_test_zip(entries: &[TestZipEntry<'_>]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut central_dir = Vec::new();

        for &(name, data, method, flags, override_crc) in entries {
            let local_offset = buf.len() as u32;
            let mut crc_hasher = Crc32Hasher::new();
            crc_hasher.update(data);
            let crc = override_crc.unwrap_or_else(|| crc_hasher.finalize());

            let compressed: Vec<u8> = match method {
                0 => data.to_vec(),
                8 => {
                    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                    enc.write_all(data).unwrap();
                    enc.finish().unwrap()
                }
                _ => data.to_vec(),
            };

            let name_bytes = name.as_bytes();
            // Local File Header (when bit 3 streaming descriptor is set, LFH sizes/crc are 0)
            let (lfh_crc, lfh_comp, lfh_uncomp) = if (flags & 0x0008) != 0 {
                (0u32, 0u32, 0u32)
            } else {
                (crc, compressed.len() as u32, data.len() as u32)
            };
            buf.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            buf.extend_from_slice(&20u16.to_le_bytes());
            buf.extend_from_slice(&flags.to_le_bytes());
            buf.extend_from_slice(&method.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&lfh_crc.to_le_bytes());
            buf.extend_from_slice(&lfh_comp.to_le_bytes());
            buf.extend_from_slice(&lfh_uncomp.to_le_bytes());
            buf.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(name_bytes);
            buf.extend_from_slice(&compressed);

            // Central Directory Header
            central_dir.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            central_dir.extend_from_slice(&20u16.to_le_bytes());
            central_dir.extend_from_slice(&20u16.to_le_bytes());
            central_dir.extend_from_slice(&flags.to_le_bytes());
            central_dir.extend_from_slice(&method.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&crc.to_le_bytes());
            central_dir.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            central_dir.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central_dir.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u16.to_le_bytes());
            central_dir.extend_from_slice(&0u32.to_le_bytes());
            central_dir.extend_from_slice(&local_offset.to_le_bytes());
            central_dir.extend_from_slice(name_bytes);
        }

        let cd_offset = buf.len() as u32;
        let cd_size = central_dir.len() as u32;
        buf.extend_from_slice(&central_dir);

        // End of Central Directory
        let count = entries.len() as u16;
        buf.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&cd_size.to_le_bytes());
        buf.extend_from_slice(&cd_offset.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    }

    #[test]
    fn crc32_matches_ieee_802_3_reference_vector() {
        let mut h = Crc32Hasher::new();
        h.update(b"123456789");
        assert_eq!(h.finalize(), 0xCBF4_3926);
    }

    #[test]
    fn selects_matching_verified_release_and_rejects_missing_digest() {
        let current = Version::parse("0.1.0").unwrap();
        let digest = format!("sha256:{}", "a".repeat(64));
        let rel = GitHubRelease {
            tag_name: "v0.2.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![GitHubAsset {
                name: "preen-0.2.0-linux-x86_64.tar.gz".into(),
                state: "uploaded".into(),
                size: 4_200_000,
                digest: Some(digest.clone()),
            }],
        };
        match rel.select(&current, "linux", "x86_64", Some("1")).unwrap() {
            Check::Available(found) => {
                assert_eq!(found.version, Version::parse("0.2.0").unwrap());
                assert_eq!(found.filename, "preen-0.2.0-linux-x86_64.tar.gz");
            }
            other => panic!("expected Available, got {other:?}"),
        }

        // Missing digest -> Unavailable
        let missing_digest = GitHubRelease {
            tag_name: "v0.2.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![GitHubAsset {
                name: "preen-0.2.0-linux-x86_64.tar.gz".into(),
                state: "uploaded".into(),
                size: 4_200_000,
                digest: None,
            }],
        };
        assert!(matches!(
            missing_digest
                .select(&current, "linux", "x86_64", Some("1"))
                .unwrap(),
            Check::Unavailable(_)
        ));

        // Draft / prerelease -> NoRelease
        let draft = GitHubRelease {
            tag_name: "v0.2.0".into(),
            draft: true,
            prerelease: false,
            assets: vec![GitHubAsset {
                name: "preen-0.2.0-linux-x86_64.tar.gz".into(),
                state: "uploaded".into(),
                size: 4_200_000,
                digest: Some(digest),
            }],
        };
        assert_eq!(
            draft
                .select(&current, "linux", "x86_64", Some("1"))
                .unwrap(),
            Check::NoRelease
        );

        // Same version -> Current
        let same = GitHubRelease {
            tag_name: "v0.1.0".into(),
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        };
        assert_eq!(
            same.select(&current, "linux", "x86_64", Some("1")).unwrap(),
            Check::Current
        );
    }

    #[test]
    fn selects_installer_matrix_across_linux_macos_and_windows() {
        let current = Version::new(0, 1, 0);
        let digest = Some(format!("sha256:{}", "b".repeat(64)));
        for (os, arch, build, expected_filename) in [
            (
                "linux",
                "x86_64",
                Some("1"),
                "preen-0.2.0-linux-x86_64.tar.gz",
            ),
            (
                "linux",
                "aarch64",
                Some("headless"),
                "preen-0.2.0-linux-aarch64-headless.tar.gz",
            ),
            ("linux", "x86_64", Some("deb"), "preen_0.2.0_amd64.deb"),
            ("linux", "aarch64", Some("deb"), "preen_0.2.0_arm64.deb"),
            (
                "linux",
                "x86_64",
                Some("rpm"),
                "preen-0.2.0-linux-x86_64.rpm",
            ),
            (
                "linux",
                "aarch64",
                Some("appimage"),
                "preen-0.2.0-linux-aarch64.AppImage",
            ),
            ("macos", "aarch64", None, "preen-0.2.0-macos-aarch64.dmg"),
            (
                "macos",
                "aarch64",
                Some("dmg"),
                "preen-0.2.0-macos-aarch64.dmg",
            ),
            ("macos", "x86_64", Some("1"), "preen-0.2.0-macos-x86_64.dmg"),
            (
                "macos",
                "aarch64",
                Some("headless"),
                "preen-0.2.0-macos-aarch64-headless.tar.gz",
            ),
            (
                "windows",
                "x86_64",
                None,
                "preen-0.2.0-windows-x86_64-portable.zip",
            ),
            (
                "windows",
                "x86_64",
                Some("1"),
                "preen-0.2.0-windows-x86_64-portable.zip",
            ),
            (
                "windows",
                "x86_64",
                Some("msi"),
                "preen-0.2.0-windows-x86_64.msi",
            ),
            (
                "windows",
                "x86_64",
                Some("headless"),
                "preen-0.2.0-windows-x86_64-headless.zip",
            ),
        ] {
            let rel = GitHubRelease {
                tag_name: "v0.2.0".into(),
                draft: false,
                prerelease: false,
                assets: vec![GitHubAsset {
                    name: expected_filename.into(),
                    state: "uploaded".into(),
                    size: 512_000,
                    digest: digest.clone(),
                }],
            };
            match rel.select(&current, os, arch, build).unwrap() {
                Check::Available(found) => assert_eq!(found.filename, expected_filename),
                other => panic!("expected Available for ({os}, {arch}, {build:?}), got {other:?}"),
            }
        }

        // Windows aarch64 has no published installer yet -> Unavailable
        let win_arm = GitHubRelease {
            tag_name: "v0.2.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![GitHubAsset {
                name: "preen-0.2.0-windows-x86_64-portable.zip".into(),
                state: "uploaded".into(),
                size: 512_000,
                digest,
            }],
        };
        assert!(matches!(
            win_arm
                .select(&current, "windows", "aarch64", Some("1"))
                .unwrap(),
            Check::Unavailable(_)
        ));
    }

    #[test]
    fn rejects_changed_truncated_and_oversized_downloads() {
        let payload = b"verified-release-payload";
        let release = Release {
            version: Version::new(0, 2, 0),
            filename: "preen-0.2.0-macos-aarch64.dmg".into(),
            size: payload.len() as u64,
            sha256: format!("{:x}", Sha256::digest(payload)),
        };
        for bad in [
            b"tampered-release-payload".as_slice(),
            b"short",
            b"verified-release-payload-extra",
        ] {
            assert!(
                release
                    .verify_download(bad, &mut tempfile::tempfile().unwrap(), |_, _| Ok(()))
                    .is_err()
            );
        }
        release
            .verify_download(&payload[..], &mut tempfile::tempfile().unwrap(), |_, _| {
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn extracts_windows_zip_executable_store_and_deflate_and_rejects_tampering() {
        let fake_pe = b"MZ-fake-preen-windows-x86_64-executable-payload-0.2.0";

        // 1) Deflate + bit-3 streaming data descriptor + root `preen.exe` + untrusted traversal entry ignored
        let zip_deflate = build_test_zip(&[
            ("../../evil.exe", b"ignore-me", 8, 0, None),
            ("skills/preen/SKILL.md", b"# Preen Skill\n", 8, 0, None),
            ("preen.exe", fake_pe, 8, 0x0008, None),
        ]);
        let rel = Release {
            version: Version::new(0, 2, 0),
            filename: "preen-0.2.0-windows-x86_64-portable.zip".into(),
            size: zip_deflate.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&zip_deflate)),
        };
        let tmp = tempfile::tempdir().unwrap();
        let out_path = tmp.path().join("preen-deflate.exe");
        {
            let mut out = File::create(&out_path).unwrap();
            rel.extract_zip_executable(Cursor::new(&zip_deflate), "preen.exe", &mut out)
                .unwrap();
        }
        assert_eq!(std::fs::read(&out_path).unwrap(), fake_pe);
        assert!(!tmp.path().join("evil.exe").exists());

        // 2) Store method + nested `<package_stem>\preen.exe` Windows backslash separator
        let zip_store = build_test_zip(&[(
            "preen-0.2.0-windows-x86_64-headless\\PREEN.EXE",
            fake_pe,
            0,
            0,
            None,
        )]);
        let headless_rel = Release {
            version: Version::new(0, 2, 0),
            filename: "preen-0.2.0-windows-x86_64-headless.zip".into(),
            size: zip_store.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&zip_store)),
        };
        let out_store = tmp.path().join("preen-store.exe");
        {
            let mut out = File::create(&out_store).unwrap();
            headless_rel
                .extract_zip_executable(Cursor::new(&zip_store), "preen.exe", &mut out)
                .unwrap();
        }
        assert_eq!(std::fs::read(&out_store).unwrap(), fake_pe);

        // 3) Bad CRC-32 must fail
        let bad_crc_zip = build_test_zip(&[("preen.exe", fake_pe, 8, 0, Some(0xDEAD_BEEF))]);
        assert!(
            rel.extract_zip_executable(
                Cursor::new(&bad_crc_zip),
                "preen.exe",
                &mut tempfile::tempfile().unwrap(),
            )
            .is_err()
        );

        // 4) Duplicate executable entries must fail
        let dup_zip = build_test_zip(&[
            ("preen.exe", fake_pe, 0, 0, None),
            (
                "preen-0.2.0-windows-x86_64-portable/preen.exe",
                fake_pe,
                0,
                0,
                None,
            ),
        ]);
        assert!(
            rel.extract_zip_executable(
                Cursor::new(&dup_zip),
                "preen.exe",
                &mut tempfile::tempfile().unwrap(),
            )
            .is_err()
        );

        // 5) Encrypted entry flag (bit 0) must fail
        let enc_zip = build_test_zip(&[("preen.exe", fake_pe, 0, 0x0001, None)]);
        assert!(
            rel.extract_zip_executable(
                Cursor::new(&enc_zip),
                "preen.exe",
                &mut tempfile::tempfile().unwrap(),
            )
            .is_err()
        );
    }

    #[test]
    fn extracts_portable_tar_gz_executable_and_rejects_missing_binary() {
        use flate2::write::GzEncoder;

        let fake_bin = b"#!/bin/sh\nprintf 'Preen 0.2.0\\n'\n";
        let mut tar_gz_bytes = Vec::new();
        {
            let enc = GzEncoder::new(&mut tar_gz_bytes, Compression::default());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_size(fake_bin.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(
                    &mut header,
                    "preen-0.2.0-macos-aarch64-headless/preen",
                    &fake_bin[..],
                )
                .unwrap();
            let enc = builder.into_inner().unwrap();
            enc.finish().unwrap();
        }

        let rel = Release {
            version: Version::new(0, 2, 0),
            filename: "preen-0.2.0-macos-aarch64-headless.tar.gz".into(),
            size: tar_gz_bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&tar_gz_bytes)),
        };
        let mut out = tempfile::tempfile().unwrap();
        rel.extract_executable(&tar_gz_bytes[..], &mut out).unwrap();

        let wrong_rel = Release {
            version: Version::new(0, 2, 0),
            filename: "preen-0.2.0-linux-x86_64-headless.tar.gz".into(),
            size: tar_gz_bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&tar_gz_bytes)),
        };
        assert!(
            wrong_rel
                .extract_executable(&tar_gz_bytes[..], &mut tempfile::tempfile().unwrap())
                .is_err()
        );
    }

    #[test]
    fn resolves_enclosing_macos_app_bundle_only_with_valid_info_plist() {
        let tmp = tempfile::tempdir().unwrap();
        let app_dir = tmp.path().join("Applications").join("Preen.app");
        let macos_dir = app_dir.join("Contents").join("MacOS");
        std::fs::create_dir_all(&macos_dir).unwrap();
        let exe = macos_dir.join("preen");
        std::fs::write(&exe, b"mach-o").unwrap();

        // Missing Info.plist -> None
        assert!(resolve_enclosing_app_bundle(&exe).is_none());

        // Present Info.plist -> Some(Preen.app)
        std::fs::write(app_dir.join("Contents").join("Info.plist"), b"<plist/>").unwrap();
        assert_eq!(resolve_enclosing_app_bundle(&exe), Some(app_dir));

        // Plain binary path -> None
        let standalone = tmp.path().join("bin").join("preen");
        assert!(resolve_enclosing_app_bundle(&standalone).is_none());
    }

    #[test]
    fn checking_excludes_concurrent_operations_and_preserves_auto_check_state() {
        use std::{sync::mpsc, thread};

        let updater = Updater::default();
        let worker = updater.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            worker.check_with(|| {
                started_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                bail!("offline test error")
            })
        });
        started_rx.recv().unwrap();
        assert_eq!(updater.snapshot().phase, UpdatePhase::Checking);
        assert!(updater.check_with(|| unreachable!()).is_err());
        assert!(updater.install().is_err());
        assert!(!updater.cancel());
        finish_tx.send(()).unwrap();
        assert!(handle.join().unwrap().is_err());

        let failed = updater.snapshot();
        assert_eq!(failed.phase, UpdatePhase::Failed);
        assert!(failed.retryable);

        // Background auto-check preserves Available state across transient network failures
        let rel = Release {
            version: Version::new(0, 2, 0),
            filename: "preen-0.2.0-macos-aarch64.dmg".into(),
            size: 128,
            sha256: "a".repeat(64),
        };
        updater
            .check_auto_with(|| Ok(Check::Available(rel)))
            .unwrap();
        assert_eq!(updater.snapshot().phase, UpdatePhase::Available);
        assert!(
            updater
                .check_auto_with(|| bail!("transient timeout"))
                .is_err()
        );
        assert_eq!(updater.snapshot().phase, UpdatePhase::Available);
        assert_eq!(updater.snapshot().target_version.as_deref(), Some("0.2.0"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn verifies_sha256_extracts_tar_and_atomically_replaces_with_rollback_on_bad_version() {
        use flate2::write::GzEncoder;
        use std::os::unix::fs::PermissionsExt;

        let make_tar = |ver: &str| -> Vec<u8> {
            let fake_bin = format!("#!/bin/sh\nprintf 'Preen {ver}\\n'\n");
            let mut tar_gz_bytes = Vec::new();
            {
                let enc = GzEncoder::new(&mut tar_gz_bytes, Compression::default());
                let mut builder = tar::Builder::new(enc);
                let mut header = tar::Header::new_gnu();
                header.set_size(fake_bin.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder
                    .append_data(
                        &mut header,
                        "preen-0.2.0-linux-x86_64/preen",
                        fake_bin.as_bytes(),
                    )
                    .unwrap();
                let enc = builder.into_inner().unwrap();
                enc.finish().unwrap();
            }
            tar_gz_bytes
        };

        let tmp = tempfile::tempdir().unwrap();
        let installed = tmp.path().join("preen");
        std::fs::write(&installed, b"#!/bin/sh\nprintf 'Preen 0.1.0\\n'\n").unwrap();
        std::fs::set_permissions(&installed, std::fs::Permissions::from_mode(0o755)).unwrap();
        let installation = linux::Installation::portable_fixture(&installed).unwrap();

        // Wrong version inside archive -> rejected before touching installed binary
        let bad_tar = make_tar("0.1.9");
        let bad_rel = Release {
            version: Version::parse("0.2.0").unwrap(),
            filename: "preen-0.2.0-linux-x86_64.tar.gz".into(),
            size: bad_tar.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&bad_tar)),
        };
        let bad_payload = tmp.path().join("bad.tar.gz");
        std::fs::write(&bad_payload, &bad_tar).unwrap();
        assert!(installation.replace(&bad_rel, &bad_payload).is_err());
        assert!(!tmp.path().join("preen.previous").exists());

        // Matching version -> verified, backed up to `preen.previous`, and atomically swapped
        let good_tar = make_tar("0.2.0");
        let good_rel = Release {
            version: Version::parse("0.2.0").unwrap(),
            filename: "preen-0.2.0-linux-x86_64.tar.gz".into(),
            size: good_tar.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&good_tar)),
        };
        let good_payload = tmp.path().join("good.tar.gz");
        let mut payload_file = File::create(&good_payload).unwrap();
        good_rel
            .verify_download(&good_tar[..], &mut payload_file, |_, _| Ok(()))
            .unwrap();
        drop(payload_file);

        installation.replace(&good_rel, &good_payload).unwrap();
        let out =
            retry_on_text_busy(|| Command::new(&installed).arg("--version").output()).unwrap();
        assert_eq!(out.stdout, b"Preen 0.2.0\n");
        assert!(tmp.path().join("preen.previous").is_file());
        // Stale inode guard prevents double replacement without restarting
        assert!(installation.replace(&good_rel, &good_payload).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn text_busy_startup_retries_are_bounded_and_other_errors_return_immediately() {
        // Transient ETXTBSY retries and eventually succeeds.
        let mut calls = 0;
        let value = retry_on_text_busy(|| {
            calls += 1;
            if calls <= 3 {
                Err(io::Error::from_raw_os_error(libc::ETXTBSY))
            } else {
                Ok("ready")
            }
        })
        .unwrap();
        assert_eq!(value, "ready");
        assert_eq!(calls, 4);

        // Non-ETXTBSY startup errors return immediately without retry.
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
            let mut calls = 0;
            let error = retry_on_text_busy(|| {
                calls += 1;
                Err::<(), _>(io::Error::from(kind))
            })
            .unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(calls, 1);
        }

        // Persistent ETXTBSY stops after the fixed retry budget and returns the last ETXTBSY.
        let mut calls = 0;
        let error = retry_on_text_busy(|| {
            calls += 1;
            Err::<(), _>(io::Error::from_raw_os_error(libc::ETXTBSY))
        })
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ETXTBSY));
        assert_eq!(calls, (TEXT_BUSY_MAX_RETRIES + 1) as usize);
    }
}
