use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use darwinite_proto::{read_message, write_message, GuestCommand, GuestEnvelope, GuestResponse};
use std::collections::hash_map::RandomState;
use std::env;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::BufReader;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TCP_AUTO_TIMEOUT: Duration = Duration::from_millis(300);
const IO_TIMEOUT: Duration = Duration::from_secs(30);
const FS_IPC_TIMEOUT: Duration = Duration::from_secs(10);
const FS_POLL_INTERVAL: Duration = Duration::from_millis(25);

static REQ_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Transport selection for communicating with `darwinited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TransportMode {
    /// Try TCP first (300ms timeout), then fall back to shared-folder IPC.
    Auto,
    /// Use TCP only.
    Tcp,
    /// Use shared-folder file-drop IPC only.
    Fs,
}

/// Identifies which transport actually handled a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportUsed {
    Tcp,
    Fs(PathBuf),
}

/// Send a `GuestCommand` using the requested transport mode.
pub fn send_command(
    addr: &str,
    mode: TransportMode,
    cmd: &GuestCommand,
) -> Result<(GuestResponse, TransportUsed)> {
    match mode {
        TransportMode::Tcp => {
            let resp = send_tcp(addr, cmd, TCP_AUTO_TIMEOUT)?;
            Ok((resp, TransportUsed::Tcp))
        }
        TransportMode::Fs => {
            let ipc_dir = default_ipc_dir()?;
            let resp = send_fs(&ipc_dir, cmd, FS_IPC_TIMEOUT)?;
            Ok((resp, TransportUsed::Fs(ipc_dir)))
        }
        TransportMode::Auto => match send_tcp(addr, cmd, TCP_AUTO_TIMEOUT) {
            Ok(resp) => Ok((resp, TransportUsed::Tcp)),
            Err(tcp_err) => {
                let ipc_dir = default_ipc_dir().with_context(|| {
                    format!("TCP failed ({tcp_err:#}) and shared-folder IPC directory is unavailable")
                })?;
                let resp = send_fs(&ipc_dir, cmd, FS_IPC_TIMEOUT).with_context(|| {
                    format!("TCP failed ({tcp_err:#}) and shared-folder IPC fallback failed")
                })?;
                Ok((resp, TransportUsed::Fs(ipc_dir)))
            }
        },
    }
}

/// Resolve `%USERPROFILE%\.darwinite\ipc` (or `$HOME/.darwinite/ipc` fallback).
pub fn default_ipc_dir() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("DARWINITE_IPC_DIR") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir));
        }
    }

    let home = env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .context("neither USERPROFILE nor HOME is set")?;
    Ok(PathBuf::from(home).join(".darwinite").join("ipc"))
}

/// Ensure `%USERPROFILE%\.darwinite\ipc\inbox` and `outbox` exist.
pub fn ensure_ipc_dirs() -> Result<(PathBuf, PathBuf)> {
    let ipc_dir = default_ipc_dir()?;
    let inbox = ipc_dir.join("inbox");
    let outbox = ipc_dir.join("outbox");
    fs::create_dir_all(&inbox)
        .with_context(|| format!("failed to create IPC inbox: {}", inbox.display()))?;
    fs::create_dir_all(&outbox)
        .with_context(|| format!("failed to create IPC outbox: {}", outbox.display()))?;
    Ok((inbox, outbox))
}

/// Ensure `%USERPROFILE%\.darwinite\ipc\auth.token` exists with a 32-byte
/// cryptographically random hex token (64 hex chars), returning the token.
pub fn ensure_auth_token() -> Result<String> {
    let ipc_dir = default_ipc_dir()?;
    fs::create_dir_all(&ipc_dir)
        .with_context(|| format!("failed to create IPC dir: {}", ipc_dir.display()))?;
    let token_path = ipc_dir.join("auth.token");

    if let Ok(existing) = fs::read_to_string(&token_path) {
        let trimmed = existing.trim();
        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(trimmed.to_string());
        }
    }

    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw)
        .map_err(|e| anyhow::anyhow!("failed to generate random IPC auth token: {e}"))?;
    let mut hex = String::with_capacity(64);
    for b in raw {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }

    fs::write(&token_path, format!("{hex}\n"))
        .with_context(|| format!("failed to write auth token: {}", token_path.display()))?;
    Ok(hex)
}

/// Return the expected path to `auth.token`.
pub fn auth_token_path() -> Result<PathBuf> {
    Ok(default_ipc_dir()?.join("auth.token"))
}

fn send_tcp(addr: &str, cmd: &GuestCommand, connect_timeout: Duration) -> Result<GuestResponse> {
    let token = ensure_auth_token()?;
    let envelope = GuestEnvelope {
        token,
        command: cmd.clone(),
    };

    let socket_addr: SocketAddr = addr
        .parse()
        .with_context(|| format!("invalid socket address: {addr}"))?;
    let stream = TcpStream::connect_timeout(&socket_addr, connect_timeout)
        .with_context(|| format!("failed to connect to darwinited at {addr}"))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;

    let mut writer = stream.try_clone()?;
    write_message(&mut writer, &envelope).context("failed to send command to darwinited")?;

    let mut reader = BufReader::new(stream);
    let resp: GuestResponse =
        read_message(&mut reader).context("failed to read response from darwinited")?;
    Ok(resp)
}

/// Write `req_<uuid>.json` into `<ipc_dir>/inbox/` and poll `<ipc_dir>/outbox/res_<uuid>.json`.
pub fn send_fs(ipc_dir: &Path, cmd: &GuestCommand, timeout: Duration) -> Result<GuestResponse> {
    let inbox = ipc_dir.join("inbox");
    let outbox = ipc_dir.join("outbox");
    fs::create_dir_all(&inbox)
        .with_context(|| format!("failed to create IPC inbox directory: {}", inbox.display()))?;
    fs::create_dir_all(&outbox)
        .with_context(|| format!("failed to create IPC outbox directory: {}", outbox.display()))?;

    let id = generate_request_id();
    let req_path = inbox.join(format!("req_{id}.json"));
    let tmp_path = inbox.join(format!(".tmp_req_{id}.json"));
    let res_path = outbox.join(format!("res_{id}.json"));

    let payload = serde_json::to_vec(cmd).context("failed to serialize GuestCommand")?;
    fs::write(&tmp_path, &payload)
        .with_context(|| format!("failed to write temp IPC request: {}", tmp_path.display()))?;
    fs::rename(&tmp_path, &req_path)
        .with_context(|| format!("failed to publish IPC request: {}", req_path.display()))?;

    let deadline = Instant::now() + timeout;
    loop {
        if res_path.exists() {
            // Brief retry if the guest is still flushing/renaming the response file.
            if let Ok(bytes) = fs::read(&res_path) {
                if !bytes.is_empty() {
                    let resp: GuestResponse = serde_json::from_slice(&bytes).with_context(|| {
                        format!("failed to parse IPC response: {}", res_path.display())
                    })?;
                    let _ = fs::remove_file(&res_path);
                    let _ = fs::remove_file(&req_path);
                    return Ok(resp);
                }
            }
        }

        if Instant::now() >= deadline {
            let _ = fs::remove_file(&req_path);
            bail!(
                "timed out after {}s waiting for darwinited IPC response at {}",
                timeout.as_secs(),
                res_path.display()
            );
        }

        thread::sleep(FS_POLL_INTERVAL);
    }
}

fn generate_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = REQ_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    let mut h1 = RandomState::new().build_hasher();
    h1.write_u128(nanos);
    h1.write_u32(pid);
    h1.write_u64(seq);
    let hi = h1.finish();

    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(hi);
    h2.write_u64(seq.wrapping_add(1));
    let lo = h2.finish();

    format!("{hi:016x}{lo:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn fs_ipc_roundtrip_and_cleanup() {
        let base = env::temp_dir().join(format!("darwinite_ipc_test_{}", generate_request_id()));
        let inbox = base.join("inbox");
        let outbox = base.join("outbox");
        fs::create_dir_all(&inbox).unwrap();
        fs::create_dir_all(&outbox).unwrap();

        let inbox_clone = inbox.clone();
        let outbox_clone = outbox.clone();
        let responder = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if let Ok(entries) = fs::read_dir(&inbox_clone) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if let Some(id) = name
                            .strip_prefix("req_")
                            .and_then(|s| s.strip_suffix(".json"))
                        {
                            let raw = fs::read(entry.path()).unwrap();
                            let cmd: GuestCommand = serde_json::from_slice(&raw).unwrap();
                            assert_eq!(cmd, GuestCommand::Ping);
                            let _ = fs::remove_file(entry.path());
                            let resp = GuestResponse::Pong {
                                macos_version: "15.2".into(),
                                hostname: "wsm-test".into(),
                            };
                            let res_file = outbox_clone.join(format!("res_{id}.json"));
                            fs::write(res_file, serde_json::to_vec(&resp).unwrap()).unwrap();
                            return;
                        }
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("mock responder did not see request in time");
        });

        let resp = send_fs(&base, &GuestCommand::Ping, Duration::from_secs(3)).unwrap();
        assert_eq!(
            resp,
            GuestResponse::Pong {
                macos_version: "15.2".into(),
                hostname: "wsm-test".into(),
            }
        );

        responder.join().unwrap();

        // Verify processed files were cleaned up.
        assert_eq!(fs::read_dir(&inbox).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&outbox).unwrap().count(), 0);

        let _ = fs::remove_dir_all(&base);
    }
}
