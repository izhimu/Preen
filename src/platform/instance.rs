//! Cross-platform single-instance lock (`File::try_lock`) and authenticated loopback wakeup IPC.
//!
//! Works identically across Linux, macOS, and Windows with `#![forbid(unsafe_code)]` and zero
//! GUI crate dependencies (`--no-default-features` compatible).

use std::{
    collections::hash_map::RandomState,
    fs::{self, File},
    hash::{BuildHasher, Hasher},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::platform::atomic_write_str;

const LOCK_FILE_NAME: &str = ".preen-gui.lock";
const WAKE_FILE_NAME: &str = ".preen-gui.wake";
const WAKE_ACK: &[u8] = b"OK\n";
const WAKE_RETRY_ATTEMPTS: usize = 20;
const WAKE_RETRY_DELAY: Duration = Duration::from_millis(50);

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Safe cross-platform single-instance lock + authenticated loopback wakeup listener.
///
/// While held, another Preen desktop launch detects the lock, authenticates over loopback using
/// the mode-`0600` token stored in `.preen-gui.wake`, invokes the primary instance's `on_wake`
/// callback, and exits cleanly.
pub struct SingleInstanceGuard {
    _lock_file: File,
    wake_addr_path: PathBuf,
    stop_flag: Arc<AtomicBool>,
    local_addr: Option<SocketAddr>,
}

impl SingleInstanceGuard {
    /// Attempts to acquire the per-user desktop lock in `data_dir`.
    ///
    /// - Returns `Ok(Some(guard))` when this process is the primary instance.
    /// - Returns `Ok(None)` when an existing running instance was successfully woken.
    /// - Returns `Err(_)` if another instance holds the lock but cannot be woken after retries.
    pub fn acquire(data_dir: &Path, on_wake: Arc<dyn Fn() + Send + Sync>) -> Result<Option<Self>> {
        fs::create_dir_all(data_dir)
            .with_context(|| format!("创建运行时目录失败：{}", data_dir.display()))?;
        let lock_path = data_dir.join(LOCK_FILE_NAME);
        let wake_addr_path = data_dir.join(WAKE_FILE_NAME);

        let lock_file = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("打开单实例锁文件失败：{}", lock_path.display()))?;

        match lock_file.try_lock() {
            Ok(()) => Self::init_primary(lock_file, wake_addr_path, on_wake).map(Some),
            Err(fs::TryLockError::WouldBlock) => {
                for attempt in 0..WAKE_RETRY_ATTEMPTS {
                    if try_send_wake(&wake_addr_path) {
                        return Ok(None);
                    }
                    // Handle clean handoff if the previous instance finished exiting mid-retry.
                    if lock_file.try_lock().is_ok() {
                        return Self::init_primary(lock_file, wake_addr_path, on_wake).map(Some);
                    }
                    if attempt + 1 < WAKE_RETRY_ATTEMPTS {
                        thread::sleep(WAKE_RETRY_DELAY);
                    }
                }
                let pid_hint = read_lock_pid(&lock_path)
                    .map(|pid| format!(" (PID {pid})"))
                    .unwrap_or_default();
                bail!(
                    "检测到已有 Preen 桌面实例正在运行{pid_hint}，但无法唤醒现有窗口（锁文件：{}）",
                    lock_path.display()
                );
            }
            Err(fs::TryLockError::Error(err)) => {
                Err(err).with_context(|| format!("锁定单实例文件失败：{}", lock_path.display()))
            }
        }
    }

    /// Convenience wrapper setting `wake_flag` whenever a secondary instance requests activation.
    pub fn acquire_or_wake(data_dir: &Path, wake_flag: Arc<AtomicBool>) -> Result<Option<Self>> {
        Self::acquire(
            data_dir,
            Arc::new(move || {
                wake_flag.store(true, Ordering::SeqCst);
            }),
        )
    }

    fn init_primary(
        mut lock_file: File,
        wake_addr_path: PathBuf,
        on_wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        // Record our PID for diagnostics (best-effort; never fatal).
        let _ = lock_file.set_len(0);
        let _ = lock_file.seek(SeekFrom::Start(0));
        let _ = writeln!(lock_file, "{}", std::process::id());
        let _ = lock_file.flush();

        let stop_flag = Arc::new(AtomicBool::new(false));
        let mut local_addr = None;

        if let Ok(listener) = TcpListener::bind(("127.0.0.1", 0))
            && let Ok(bound_addr) = listener.local_addr()
        {
            let token = generate_wake_token();
            // Remove any stale file first so `atomic_write_str` always applies fresh `0600` perms.
            let _ = fs::remove_file(&wake_addr_path);
            if atomic_write_str(&wake_addr_path, &format!("{bound_addr} {token}\n")).is_ok() {
                let stop_bg = Arc::clone(&stop_flag);
                let expected = format!("WAKE {token}");
                let spawn_ok = thread::Builder::new()
                    .name("preen-gui-wake".into())
                    .spawn(move || serve_wake_loop(listener, stop_bg, expected, on_wake))
                    .is_ok();
                if spawn_ok {
                    local_addr = Some(bound_addr);
                } else {
                    let _ = fs::remove_file(&wake_addr_path);
                }
            }
        }

        Ok(Self {
            _lock_file: lock_file,
            wake_addr_path,
            stop_flag,
            local_addr,
        })
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = fs::remove_file(&self.wake_addr_path);
        if let Some(addr) = self.local_addr {
            // Wake the blocking `TcpListener::incoming()` thread so it exits immediately.
            let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(50));
        }
    }
}

/// Sends an authenticated loopback wakeup request to an already-running Preen GUI instance
/// registered in `data_dir`. Returns `true` when the running instance verified the token and acked.
pub fn try_wake_running_instance(data_dir: &Path) -> bool {
    try_send_wake(&data_dir.join(WAKE_FILE_NAME))
}

fn serve_wake_loop(
    listener: TcpListener,
    stop_flag: Arc<AtomicBool>,
    expected_line: String,
    on_wake: Arc<dyn Fn() + Send + Sync>,
) {
    for incoming in listener.incoming() {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }
        let Ok(mut stream) = incoming else {
            break;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let mut line = String::new();
        if let Ok(stream_clone) = stream.try_clone() {
            let mut reader = BufReader::new(stream_clone.take(256));
            if reader.read_line(&mut line).is_ok() && line.trim() == expected_line {
                on_wake();
                let _ = stream.write_all(WAKE_ACK);
                let _ = stream.flush();
            }
        }
    }
}

fn try_send_wake(wake_addr_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(wake_addr_path) else {
        return false;
    };
    let mut parts = raw.split_whitespace();
    let Some(addr_str) = parts.next() else {
        return false;
    };
    let Some(token) = parts.next() else {
        return false;
    };
    if token.len() < 16 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    let Ok(addr) = addr_str.parse::<SocketAddr>() else {
        return false;
    };
    if !addr.ip().is_loopback() {
        return false;
    }
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    if stream
        .write_all(format!("WAKE {token}\n").as_bytes())
        .is_err()
    {
        return false;
    }
    let mut ack = [0u8; WAKE_ACK.len()];
    stream.read_exact(&mut ack).is_ok() && ack == WAKE_ACK
}

fn read_lock_pid(lock_path: &Path) -> Option<u32> {
    fs::read_to_string(lock_path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&pid| pid > 0)
}

/// Generates a 128-bit lowercase hex authentication token using OS entropy without `unsafe` or
/// extra crates (`RandomState` seeds SipHash from OS CSPRNG; Unix also mixes `/dev/urandom`).
fn generate_wake_token() -> String {
    let mut hasher = Sha256::new();

    #[cfg(unix)]
    if let Ok(mut urandom) = File::open("/dev/urandom") {
        let mut buf = [0u8; 32];
        if urandom.read_exact(&mut buf).is_ok() {
            hasher.update(buf);
        }
    }

    for round in 0u64..8 {
        let mut sip = RandomState::new().build_hasher();
        sip.write_u64(round);
        hasher.update(sip.finish().to_le_bytes());
    }
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    if let Ok(dur) = SystemTime::now().duration_since(UNIX_EPOCH) {
        hasher.update(dur.as_nanos().to_le_bytes());
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use tempfile::TempDir;

    #[test]
    fn authenticated_wake_triggers_primary_and_rejects_bad_token() {
        let tmp = TempDir::new().expect("tempdir");
        let woken = Arc::new(AtomicUsize::new(0));
        let woken_cb = Arc::clone(&woken);

        let guard = SingleInstanceGuard::acquire(
            tmp.path(),
            Arc::new(move || {
                woken_cb.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("primary lock")
        .expect("must acquire primary instance");

        // Verify wake file permissions on Unix are strictly 0600.
        let wake_path = tmp.path().join(WAKE_FILE_NAME);
        assert!(wake_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&wake_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Send a forged wake request with an invalid token -> must NOT trigger callback.
        let raw = fs::read_to_string(&wake_path).unwrap();
        let addr: SocketAddr = raw.split_whitespace().next().unwrap().parse().unwrap();
        let mut rogue = TcpStream::connect(addr).unwrap();
        rogue
            .write_all(b"WAKE 00000000000000000000000000000000\n")
            .unwrap();
        let mut buf = [0u8; 4];
        let _ = rogue.set_read_timeout(Some(Duration::from_millis(150)));
        assert!(rogue.read(&mut buf).unwrap_or(0) == 0);
        assert_eq!(woken.load(Ordering::SeqCst), 0);

        // Authentic wake call succeeds and fires callback.
        assert!(try_wake_running_instance(tmp.path()));
        assert_eq!(woken.load(Ordering::SeqCst), 1);

        // Second `acquire` wakes existing primary and returns `Ok(None)`.
        let secondary =
            SingleInstanceGuard::acquire(tmp.path(), Arc::new(|| {})).expect("secondary wake");
        assert!(secondary.is_none());
        assert_eq!(woken.load(Ordering::SeqCst), 2);

        // Dropping primary cleans up wake file and allows fresh re-acquisition.
        drop(guard);
        assert!(!wake_path.exists());
        assert!(!try_wake_running_instance(tmp.path()));

        let reacquired = SingleInstanceGuard::acquire(tmp.path(), Arc::new(|| {}))
            .expect("reacquire after drop");
        assert!(reacquired.is_some());
    }
}
