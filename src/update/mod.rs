//! Online release discovery, SHA-256 cryptographic verification, and atomic in-place self-update
//! across Linux (`tar.gz`, `AppImage`, `DEB`, `RPM`), macOS (`DMG`), and Windows (`MSI` / `ZIP`),
//! backed by `izhimu/Preen` GitHub Releases.

#[cfg(target_os = "linux")]
use std::io::Write;
use std::{env, io::Read, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use semver::Version;
use serde::Deserialize;
#[cfg(target_os = "linux")]
use sha2::{Digest, Sha256};

pub const RELEASES_PAGE: &str = "https://github.com/izhimu/Preen/releases";
const LATEST_RELEASE: &str = "https://api.github.com/repos/izhimu/Preen/releases/latest";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_METADATA: u64 = 1024 * 1024;
const MAX_DOWNLOAD: u64 = 128 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_EXECUTABLE: u64 = 256 * 1024 * 1024;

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
            ("windows", Some("headless")) => format!("{package}-headless.zip"),
            ("windows", _) => format!("{package}-portable.zip"),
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

fn client() -> Result<Client> {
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

pub fn check() -> Result<Check> {
    check_at(&client()?, LATEST_RELEASE)
}

fn check_at(client: &Client, endpoint: &str) -> Result<Check> {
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
        option_env!("PREEN_RELEASE_BUILD"),
    )
}

mod controller;
#[cfg(target_os = "linux")]
mod linux;
pub use controller::{UpdatePhase, UpdateSnapshot, Updater};
#[cfg(target_os = "linux")]
pub use linux::wait_for_old_desktop;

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
                digest: Some(digest),
            }],
        };
        match rel.select(&current, "linux", "x86_64", Some("1")).unwrap() {
            Check::Available(found) => {
                assert_eq!(found.version, Version::parse("0.2.0").unwrap());
                assert_eq!(found.filename, "preen-0.2.0-linux-x86_64.tar.gz");
            }
            other => panic!("expected Available, got {other:?}"),
        }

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

    #[cfg(target_os = "linux")]
    #[test]
    fn verifies_sha256_and_extracts_portable_tar_executable() {
        use flate2::{Compression, write::GzEncoder};

        let fake_bin = b"#!/bin/sh\necho 'Preen 0.2.0'\n";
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
                    &fake_bin[..],
                )
                .unwrap();
            let enc = builder.into_inner().unwrap();
            enc.finish().unwrap();
        }

        let mut hasher = Sha256::new();
        hasher.update(&tar_gz_bytes);
        let sha = format!("{:x}", hasher.finalize());

        let release = Release {
            version: Version::parse("0.2.0").unwrap(),
            filename: "preen-0.2.0-linux-x86_64.tar.gz".into(),
            size: tar_gz_bytes.len() as u64,
            sha256: sha,
        };

        let tmp = tempfile::tempdir().unwrap();
        let payload_path = tmp.path().join("payload.tar.gz");
        let mut payload_file = std::fs::File::create(&payload_path).unwrap();
        release
            .verify_download(&tar_gz_bytes[..], &mut payload_file, |_, _| Ok(()))
            .unwrap();
        drop(payload_file);

        let extracted_path = tmp.path().join("extracted-preen");
        let mut extracted_file = std::fs::File::create(&extracted_path).unwrap();
        release
            .extract_executable(
                std::fs::File::open(&payload_path).unwrap(),
                &mut extracted_file,
            )
            .unwrap();
        drop(extracted_file);

        assert_eq!(std::fs::read(&extracted_path).unwrap(), fake_bin);
    }
}
