//! Hardened host-guest framing bridge and safe guest command builder.
//!
//! Replaces `src/wsm-runtime/src/guest_bridge.cpp` and the framing/quoting
//! logic in `src/wsm-runtime/src/window_streamer.cpp`:
//! - Strict POSIX single-quoting (`'...'`) so `$(...)`, backticks, and `$VAR`
//!   never expand in `/bin/zsh -s` or `scp`
//! - Bounds-checked `WSM1` frame decoding (`wsm-proto`)
//! - Bounded VNC `DesktopSize` / `ServerCutText` validation (no `UINT32_MAX` OOM)
//! - Tracked worker thread joined on `stop()` (no `.detach()` UAF)

use std::fmt;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use wsm_proto::{AudioPcmHeader, FrameHeader, MsgType, ProtoError, WindowFrameHeader};
use wsm_security::{validate_bundle_id, SecurityError};

pub const MAX_VNC_DIM: u16 = 8192;
pub const MAX_VNC_CUT_TEXT: u32 = 4 * 1024 * 1024; // 4 MiB

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    Proto(ProtoError),
    Security(SecurityError),
    InvalidAudioChannels { expected: u16, actual: u16 },
    VncLimitExceeded,
    ControlCharInArg,
    Io(String),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Proto(e) => write!(f, "protocol error: {e}"),
            Self::Security(e) => write!(f, "security error: {e}"),
            Self::InvalidAudioChannels { expected, actual } => {
                write!(f, "audio channel mismatch: expected {expected}, got {actual}")
            }
            Self::VncLimitExceeded => write!(f, "VNC dimensions or text exceeded safety limit"),
            Self::ControlCharInArg => write!(f, "guest argument contains NUL or newline"),
            Self::Io(s) => write!(f, "I/O error: {s}"),
        }
    }
}

impl std::error::Error for BridgeError {}

impl From<ProtoError> for BridgeError {
    fn from(e: ProtoError) -> Self {
        Self::Proto(e)
    }
}

impl From<SecurityError> for BridgeError {
    fn from(e: SecurityError) -> Self {
        Self::Security(e)
    }
}

impl From<io::Error> for BridgeError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// Safely single-quotes an argument for `/bin/zsh` or `sh`, preventing
/// `$(...)`, backtick, and `$VAR` expansion (unlike `WindowStreamer::quote_arg`).
pub fn posix_single_quote(arg: &str) -> Result<String, BridgeError> {
    if arg.contains('\0') || arg.contains('\n') || arg.contains('\r') {
        return Err(BridgeError::ControlCharInArg);
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    Ok(out)
}

/// Builds a safe guest `open -b <bundle_id>` command string.
pub fn build_launch_app_cmd(bundle_id: &str) -> Result<String, BridgeError> {
    let valid = validate_bundle_id(bundle_id)?;
    let quoted = posix_single_quote(valid)?;
    Ok(format!("open -b {quoted}"))
}

/// Validates VNC `DesktopSize` pseudo-encoding dimensions before allocating.
pub fn validate_vnc_desktop_size(width: u16, height: u16) -> Result<(), BridgeError> {
    if width == 0 || height == 0 || width > MAX_VNC_DIM || height > MAX_VNC_DIM {
        return Err(BridgeError::VncLimitExceeded);
    }
    Ok(())
}

/// Validates VNC `ServerCutText` length before allocating.
pub fn validate_vnc_cut_text_len(len: u32) -> Result<(), BridgeError> {
    if len > MAX_VNC_CUT_TEXT {
        return Err(BridgeError::VncLimitExceeded);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedPacket {
    WindowFrame {
        header: WindowFrameHeader,
        pixels: Vec<u8>,
    },
    AudioPcm {
        header: AudioPcmHeader,
        samples: Vec<u8>,
    },
    Other {
        header: FrameHeader,
        payload: Vec<u8>,
    },
}

/// Reads and validates one `WSM1` packet from `reader`.
pub fn read_packet<R: Read>(reader: &mut R, expected_audio_channels: u16) -> Result<DecodedPacket, BridgeError> {
    let mut hdr_buf = [0u8; FrameHeader::WIRE_SIZE];
    reader.read_exact(&mut hdr_buf)?;
    let hdr = FrameHeader::decode(&hdr_buf)?;

    let mut payload = vec![0u8; hdr.payload_size as usize];
    if !payload.is_empty() {
        reader.read_exact(&mut payload)?;
    }

    match hdr.msg_type {
        MsgType::WindowFrame => {
            let wf = WindowFrameHeader::decode(&payload)?;
            let needed = wf.pixel_byte_len()?;
            let pixel_slice = &payload[WindowFrameHeader::WIRE_SIZE..];
            if pixel_slice.len() < needed {
                return Err(BridgeError::Proto(ProtoError::Truncated {
                    expected: needed,
                    actual: pixel_slice.len(),
                }));
            }
            Ok(DecodedPacket::WindowFrame {
                header: wf,
                pixels: pixel_slice[..needed].to_vec(),
            })
        }
        MsgType::AudioPcmOut | MsgType::AudioPcmIn => {
            let ah = AudioPcmHeader::decode(&payload)?;
            if ah.channels != expected_audio_channels {
                return Err(BridgeError::InvalidAudioChannels {
                    expected: expected_audio_channels,
                    actual: ah.channels,
                });
            }
            let needed = ah.expected_pcm_bytes()?;
            let pcm_slice = &payload[AudioPcmHeader::WIRE_SIZE..];
            if pcm_slice.len() < needed {
                return Err(BridgeError::Proto(ProtoError::Truncated {
                    expected: needed,
                    actual: pcm_slice.len(),
                }));
            }
            Ok(DecodedPacket::AudioPcm {
                header: ah,
                samples: pcm_slice[..needed].to_vec(),
            })
        }
        _ => Ok(DecodedPacket::Other {
            header: hdr,
            payload,
        }),
    }
}

pub fn write_packet<W: Write>(writer: &mut W, hdr: &FrameHeader, payload: &[u8]) -> Result<(), BridgeError> {
    writer.write_all(&hdr.encode())?;
    if !payload.is_empty() {
        writer.write_all(payload)?;
    }
    writer.flush()?;
    Ok(())
}

/// Lifecycle-managed bridge worker (always joined on `stop()`/`Drop`).
pub struct BridgeWorker {
    running: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl BridgeWorker {
    pub fn spawn<F>(f: F) -> Self
    where
        F: FnOnce(Arc<AtomicBool>) + Send + 'static,
    {
        let running = Arc::new(AtomicBool::new(true));
        let r = Arc::clone(&running);
        let handle = thread::spawn(move || f(r));
        Self {
            running,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for BridgeWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use wsm_proto::Channel;

    #[test]
    fn posix_single_quote_blocks_zsh_expansion() {
        let q = posix_single_quote("$(calc) `id` $HOME 'test'").unwrap();
        assert_eq!(q, "'$(calc) `id` $HOME '\\''test'\\'''");
        assert!(posix_single_quote("bad\nline").is_err());
        assert!(build_launch_app_cmd("com.apple.Safari").is_ok());
        assert!(build_launch_app_cmd("com.apple.$(id)").is_err());
    }

    #[test]
    fn vnc_bounds_reject_oversize_allocations() {
        assert!(validate_vnc_desktop_size(1920, 1080).is_ok());
        assert!(validate_vnc_desktop_size(65535, 65535).is_err());
        assert!(validate_vnc_cut_text_len(u32::MAX).is_err());
    }

    #[test]
    fn rejects_audio_channel_mismatch() {
        let mut payload = vec![0u8; AudioPcmHeader::WIRE_SIZE + 8];
        payload[0..4].copy_from_slice(&48000u32.to_le_bytes());
        payload[4..6].copy_from_slice(&1u16.to_le_bytes()); // mono instead of stereo (2)
        payload[6..8].copy_from_slice(&32u16.to_le_bytes());
        payload[8..12].copy_from_slice(&2u32.to_le_bytes());

        let hdr = FrameHeader::new(Channel::Audio, MsgType::AudioPcmOut, 1, payload.len() as u32).unwrap();
        let mut wire = Vec::new();
        write_packet(&mut wire, &hdr, &payload).unwrap();

        let err = read_packet(&mut Cursor::new(&wire), 2).unwrap_err();
        assert_eq!(
            err,
            BridgeError::InvalidAudioChannels {
                expected: 2,
                actual: 1
            }
        );
    }

    #[test]
    fn bridge_worker_joins_cleanly() {
        let mut w = BridgeWorker::spawn(|running| {
            while running.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
        });
        w.stop();
    }
}
