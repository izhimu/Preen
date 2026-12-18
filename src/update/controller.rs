use super::*;
use serde::Serialize;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdatePhase {
    Idle,
    Checking,
    Available,
    Downloading,
    Verifying,
    Installing,
    ReadyToRestart,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
pub struct UpdateSnapshot {
    pub current_version: String,
    pub target_version: Option<String>,
    pub supported: bool,
    pub phase: UpdatePhase,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub message: Option<String>,
    pub retryable: bool,
}

struct State {
    snapshot: UpdateSnapshot,
    release: Option<Release>,
    cancel: bool,
    #[cfg(target_os = "linux")]
    restarting: bool,
}

#[derive(Clone)]
pub struct Updater {
    state: Arc<Mutex<State>>,
    #[cfg(target_os = "linux")]
    installation: Option<Arc<linux::Installation>>,
}

impl Default for Updater {
    fn default() -> Self {
        #[cfg(target_os = "linux")]
        let (installation, supported, hint) = match linux::Installation::detect() {
            Ok(value) => (Some(Arc::new(value)), true, None),
            Err(_) if option_env!("PREEN_RELEASE_BUILD").is_none() => (None, false, None),
            Err(error) => (None, false, Some(format!("{error:#}"))),
        };
        #[cfg(not(target_os = "linux"))]
        let (supported, hint) = (false, None);
        Self {
            state: Arc::new(Mutex::new(State {
                snapshot: UpdateSnapshot {
                    current_version: VERSION.into(),
                    target_version: None,
                    supported,
                    phase: UpdatePhase::Idle,
                    downloaded_bytes: None,
                    total_bytes: None,
                    message: hint,
                    retryable: false,
                },
                release: None,
                cancel: false,
                #[cfg(target_os = "linux")]
                restarting: false,
            })),
            #[cfg(target_os = "linux")]
            installation,
        }
    }
}

impl State {
    fn available(&mut self, release: Release) {
        self.snapshot.phase = UpdatePhase::Available;
        self.snapshot.target_version = Some(release.version.to_string());
        self.release = Some(release);
    }

    fn fail(&mut self, error: &anyhow::Error) {
        self.snapshot.phase = UpdatePhase::Failed;
        self.snapshot.message = Some(format!("{error:#}"));
        self.snapshot.retryable = true;
    }
}

impl Updater {
    pub fn snapshot(&self) -> UpdateSnapshot {
        self.state.lock().unwrap().snapshot.clone()
    }

    pub fn check(&self) -> Result<()> {
        self.check_internal(false, super::check)
    }

    pub fn check_auto(&self) -> Result<()> {
        self.check_internal(true, super::check)
    }

    fn check_internal(
        &self,
        silent_failure: bool,
        fetch: impl FnOnce() -> Result<Check>,
    ) -> Result<()> {
        let previous = {
            let mut state = self.state.lock().unwrap();
            ensure!(
                matches!(
                    state.snapshot.phase,
                    UpdatePhase::Idle | UpdatePhase::Available | UpdatePhase::Failed
                ),
                "更新操作正在执行或等待重启"
            );
            let previous = silent_failure.then(|| (state.snapshot.clone(), state.release.clone()));
            state.snapshot.phase = UpdatePhase::Checking;
            state.snapshot.downloaded_bytes = None;
            state.snapshot.total_bytes = None;
            state.snapshot.target_version = None;
            state.snapshot.message = None;
            state.snapshot.retryable = false;
            state.release = None;
            previous
        };
        let result = fetch();
        let mut state = self.state.lock().unwrap();
        state.snapshot.phase = UpdatePhase::Idle;
        state.snapshot.message = match result {
            Ok(Check::Current) => Some("当前已是最新版本。".into()),
            Ok(Check::NoRelease) => Some("暂无正式发行版。".into()),
            Ok(Check::Unavailable(version)) => {
                state.snapshot.target_version = Some(version.to_string());
                Some(format!(
                    "已发布 v{version}，请从 GitHub Releases 下载适用发行包。"
                ))
            }
            Ok(Check::Available(release)) => {
                state.available(release);
                (!state.snapshot.supported)
                    .then(|| "请通过 GitHub Releases 下载新版本安装包完成升级".into())
            }
            Err(error) => {
                if let Some((prev_snapshot, prev_release)) = previous {
                    if prev_snapshot.phase == UpdatePhase::Available
                        || prev_snapshot.target_version.is_some()
                    {
                        state.snapshot = prev_snapshot;
                        state.release = prev_release;
                    } else {
                        state.snapshot.phase = UpdatePhase::Idle;
                        state.snapshot.message = None;
                        state.snapshot.retryable = false;
                    }
                } else {
                    state.fail(&error);
                }
                return Err(error);
            }
        };
        Ok(())
    }

    pub fn install(&self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        bail!("请通过 GitHub Releases 下载新版本安装包完成升级");
        #[cfg(target_os = "linux")]
        {
            let installation = self
                .installation
                .as_ref()
                .context("当前为源码构建，请前往 GitHub Releases 下载正式发行包升级")?;
            let release = {
                let mut state = self.state.lock().unwrap();
                ensure!(
                    state.snapshot.phase == UpdatePhase::Available,
                    "请先检查更新并确认存在可用版本"
                );
                let release = state.release.clone().context("缺少已确认的发行包")?;
                state.snapshot.phase = UpdatePhase::Downloading;
                state.snapshot.message = None;
                state.snapshot.downloaded_bytes = Some(0);
                state.snapshot.total_bytes = Some(release.size);
                state.cancel = false;
                release
            };
            let result = installation.install(&release, self);
            let mut state = self.state.lock().unwrap();
            if state.cancel {
                state.cancel = false;
                state.snapshot.phase = UpdatePhase::Available;
                state.snapshot.message = Some("下载已取消，可随时重新安装。".into());
                state.snapshot.downloaded_bytes = None;
                state.snapshot.total_bytes = None;
                return Ok(());
            }
            match &result {
                Ok(()) => state.snapshot.phase = UpdatePhase::ReadyToRestart,
                Err(error) => state.fail(error),
            }
            result
        }
    }

    pub fn cancel(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.snapshot.phase != UpdatePhase::Downloading || state.cancel {
            return false;
        }
        state.cancel = true;
        state.snapshot.message = Some("正在取消下载…".into());
        true
    }

    #[cfg(target_os = "linux")]
    pub(super) fn progress(&self, phase: UpdatePhase, bytes: u64) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        ensure!(!state.cancel, "下载已取消");
        state.snapshot.phase = phase;
        state.snapshot.downloaded_bytes = Some(bytes);
        Ok(())
    }

    pub fn restart(&self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        bail!("请完成手动升级后重新启动 Preen");
        #[cfg(target_os = "linux")]
        {
            let installation = self.installation.as_ref().context("缺少已安装程序路径")?;
            let version = {
                let mut state = self.state.lock().unwrap();
                ensure!(
                    state.snapshot.phase == UpdatePhase::ReadyToRestart && !state.restarting,
                    "尚未就绪或已安排重启"
                );
                let version = state
                    .snapshot
                    .target_version
                    .clone()
                    .context("缺少目标版本")?;
                state.restarting = true;
                version
            };
            let result = installation.restart(&version);
            let mut state = self.state.lock().unwrap();
            match &result {
                Ok(()) => {
                    state.snapshot.retryable = false;
                    state.snapshot.message = None;
                }
                Err(error) => {
                    state.restarting = false;
                    state.snapshot.retryable = true;
                    state.snapshot.message = Some(format!("{error:#}"));
                }
            }
            result
        }
    }
}
