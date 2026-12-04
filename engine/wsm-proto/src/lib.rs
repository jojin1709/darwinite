//! Wire protocol definitions and bounds-checked codecs for WSM.
//!
//! Mirrors `src/wsm-proto/include/wsm/protocol.hpp` without unaligned
//! packed-struct UB or unchecked arithmetic.

use std::fmt;

pub const WSM_MAGIC: u32 = 0x5753_4D31; // "WSM1"
pub const WSM_PROTO_VERSION: u16 = 1;
pub const WSM_MAX_PAYLOAD_SIZE: u32 = 64 * 1024 * 1024; // 64 MiB
pub const WSM_MAX_FRAME_DIM: u32 = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum Channel {
    Control = 1,
    Window = 2,
    Clipboard = 3,
    Audio = 4,
    GpuControl = 5,
    FileSync = 6,
}

impl TryFrom<u16> for Channel {
    type Error = ProtoError;

    fn try_from(value: u16) -> Result<Self, ProtoError> {
        match value {
            1 => Ok(Self::Control),
            2 => Ok(Self::Window),
            3 => Ok(Self::Clipboard),
            4 => Ok(Self::Audio),
            5 => Ok(Self::GpuControl),
            6 => Ok(Self::FileSync),
            _ => Err(ProtoError::InvalidChannel(value)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum MsgType {
    Hello = 0x0001,
    HelloAck = 0x0002,
    Ping = 0x0003,
    Pong = 0x0004,
    LaunchApp = 0x0010,
    LaunchAppReply = 0x0011,
    TerminateApp = 0x0012,
    ListApps = 0x0013,
    ListAppsReply = 0x0014,
    ProcessExited = 0x0015,
    GuestShutdown = 0x0016,
    GuestStats = 0x0017,

    WindowCreated = 0x0100,
    WindowDestroyed = 0x0101,
    WindowUpdated = 0x0102,
    WindowFrame = 0x0103,
    WindowIcon = 0x0104,
    MenuUpdated = 0x0105,

    InputKey = 0x0120,
    InputMouseMove = 0x0121,
    InputMouseButton = 0x0122,
    InputScroll = 0x0123,
    InputText = 0x0124,
    WindowAction = 0x0125,

    ClipboardOffer = 0x0200,
    ClipboardData = 0x0201,
    ClipboardRequest = 0x0202,

    AudioConfig = 0x0300,
    AudioPcmOut = 0x0301,
    AudioPcmIn = 0x0302,
    AudioVolume = 0x0303,

    Error = 0xFFFF,
}

impl TryFrom<u16> for MsgType {
    type Error = ProtoError;

    fn try_from(value: u16) -> Result<Self, ProtoError> {
        match value {
            0x0001 => Ok(Self::Hello),
            0x0002 => Ok(Self::HelloAck),
            0x0003 => Ok(Self::Ping),
            0x0004 => Ok(Self::Pong),
            0x0010 => Ok(Self::LaunchApp),
            0x0011 => Ok(Self::LaunchAppReply),
            0x0012 => Ok(Self::TerminateApp),
            0x0013 => Ok(Self::ListApps),
            0x0014 => Ok(Self::ListAppsReply),
            0x0015 => Ok(Self::ProcessExited),
            0x0016 => Ok(Self::GuestShutdown),
            0x0017 => Ok(Self::GuestStats),
            0x0100 => Ok(Self::WindowCreated),
            0x0101 => Ok(Self::WindowDestroyed),
            0x0102 => Ok(Self::WindowUpdated),
            0x0103 => Ok(Self::WindowFrame),
            0x0104 => Ok(Self::WindowIcon),
            0x0105 => Ok(Self::MenuUpdated),
            0x0120 => Ok(Self::InputKey),
            0x0121 => Ok(Self::InputMouseMove),
            0x0122 => Ok(Self::InputMouseButton),
            0x0123 => Ok(Self::InputScroll),
            0x0124 => Ok(Self::InputText),
            0x0125 => Ok(Self::WindowAction),
            0x0200 => Ok(Self::ClipboardOffer),
            0x0201 => Ok(Self::ClipboardData),
            0x0202 => Ok(Self::ClipboardRequest),
            0x0300 => Ok(Self::AudioConfig),
            0x0301 => Ok(Self::AudioPcmOut),
            0x0302 => Ok(Self::AudioPcmIn),
            0x0303 => Ok(Self::AudioVolume),
            0xFFFF => Ok(Self::Error),
            _ => Err(ProtoError::InvalidMsgType(value)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    Truncated { expected: usize, actual: usize },
    InvalidMagic(u32),
    UnsupportedVersion(u16),
    InvalidChannel(u16),
    InvalidMsgType(u16),
    PayloadTooLarge(u32),
    InvalidFrameDimensions,
    IntegerOverflow,
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { expected, actual } => {
                write!(f, "truncated buffer: expected {expected} bytes, got {actual}")
            }
            Self::InvalidMagic(m) => write!(f, "invalid magic: 0x{m:08x}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported protocol version: {v}"),
            Self::InvalidChannel(c) => write!(f, "invalid channel: {c}"),
            Self::InvalidMsgType(t) => write!(f, "invalid message type: 0x{t:04x}"),
            Self::PayloadTooLarge(s) => write!(f, "payload size {s} exceeds max {WSM_MAX_PAYLOAD_SIZE}"),
            Self::InvalidFrameDimensions => write!(f, "invalid frame dimensions, stride, or dirty rect"),
            Self::IntegerOverflow => write!(f, "arithmetic overflow in protocol payload"),
        }
    }
}

impl std::error::Error for ProtoError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub magic: u32,
    pub version: u16,
    pub channel: Channel,
    pub msg_type: MsgType,
    pub flags: u16,
    pub seq: u32,
    pub payload_size: u32,
}

impl FrameHeader {
    pub const WIRE_SIZE: usize = 20;

    pub fn new(channel: Channel, msg_type: MsgType, seq: u32, payload_size: u32) -> Result<Self, ProtoError> {
        if payload_size > WSM_MAX_PAYLOAD_SIZE {
            return Err(ProtoError::PayloadTooLarge(payload_size));
        }
        Ok(Self {
            magic: WSM_MAGIC,
            version: WSM_PROTO_VERSION,
            channel,
            msg_type,
            flags: 0,
            seq,
            payload_size,
        })
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(ProtoError::Truncated {
                expected: Self::WIRE_SIZE,
                actual: buf.len(),
            });
        }
        let magic = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        if magic != WSM_MAGIC {
            return Err(ProtoError::InvalidMagic(magic));
        }
        let version = u16::from_le_bytes(buf[4..6].try_into().unwrap());
        if version != WSM_PROTO_VERSION {
            return Err(ProtoError::UnsupportedVersion(version));
        }
        let channel = Channel::try_from(u16::from_le_bytes(buf[6..8].try_into().unwrap()))?;
        let msg_type = MsgType::try_from(u16::from_le_bytes(buf[8..10].try_into().unwrap()))?;
        let flags = u16::from_le_bytes(buf[10..12].try_into().unwrap());
        let seq = u32::from_le_bytes(buf[12..16].try_into().unwrap());
        let payload_size = u32::from_le_bytes(buf[16..20].try_into().unwrap());
        if payload_size > WSM_MAX_PAYLOAD_SIZE {
            return Err(ProtoError::PayloadTooLarge(payload_size));
        }
        Ok(Self {
            magic,
            version,
            channel,
            msg_type,
            flags,
            seq,
            payload_size,
        })
    }

    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        let mut out = [0u8; Self::WIRE_SIZE];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..6].copy_from_slice(&self.version.to_le_bytes());
        out[6..8].copy_from_slice(&(self.channel as u16).to_le_bytes());
        out[8..10].copy_from_slice(&(self.msg_type as u16).to_le_bytes());
        out[10..12].copy_from_slice(&self.flags.to_le_bytes());
        out[12..16].copy_from_slice(&self.seq.to_le_bytes());
        out[16..20].copy_from_slice(&self.payload_size.to_le_bytes());
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowFrameHeader {
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixel_format: u32,
    pub dirty_x: u32,
    pub dirty_y: u32,
    pub dirty_w: u32,
    pub dirty_h: u32,
    pub iosurface_id: u64,
    pub timestamp_us: u64,
}

impl WindowFrameHeader {
    pub const WIRE_SIZE: usize = 56;

    /// Decodes and validates frame geometry, stride, and dirty rectangle bounds
    /// using checked arithmetic to prevent integer overflow and OOB reads.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(ProtoError::Truncated {
                expected: Self::WIRE_SIZE,
                actual: buf.len(),
            });
        }
        let hdr = Self {
            window_id: u64::from_le_bytes(buf[0..8].try_into().unwrap()),
            width: u32::from_le_bytes(buf[8..12].try_into().unwrap()),
            height: u32::from_le_bytes(buf[12..16].try_into().unwrap()),
            stride: u32::from_le_bytes(buf[16..20].try_into().unwrap()),
            pixel_format: u32::from_le_bytes(buf[20..24].try_into().unwrap()),
            dirty_x: u32::from_le_bytes(buf[24..28].try_into().unwrap()),
            dirty_y: u32::from_le_bytes(buf[28..32].try_into().unwrap()),
            dirty_w: u32::from_le_bytes(buf[32..36].try_into().unwrap()),
            dirty_h: u32::from_le_bytes(buf[36..40].try_into().unwrap()),
            iosurface_id: u64::from_le_bytes(buf[40..48].try_into().unwrap()),
            timestamp_us: u64::from_le_bytes(buf[48..56].try_into().unwrap()),
        };
        hdr.validate()?;
        Ok(hdr)
    }

    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.width == 0
            || self.height == 0
            || self.width > WSM_MAX_FRAME_DIM
            || self.height > WSM_MAX_FRAME_DIM
        {
            return Err(ProtoError::InvalidFrameDimensions);
        }
        let min_stride = self.width.checked_mul(4).ok_or(ProtoError::IntegerOverflow)?;
        if self.stride < min_stride {
            return Err(ProtoError::InvalidFrameDimensions);
        }
        let dirty_end_x = self
            .dirty_x
            .checked_add(self.dirty_w)
            .ok_or(ProtoError::IntegerOverflow)?;
        let dirty_end_y = self
            .dirty_y
            .checked_add(self.dirty_h)
            .ok_or(ProtoError::IntegerOverflow)?;
        if dirty_end_x > self.width || dirty_end_y > self.height {
            return Err(ProtoError::InvalidFrameDimensions);
        }
        let bytes = self.pixel_byte_len()?;
        if bytes > WSM_MAX_PAYLOAD_SIZE as usize {
            return Err(ProtoError::PayloadTooLarge(bytes as u32));
        }
        Ok(())
    }

    pub fn pixel_byte_len(&self) -> Result<usize, ProtoError> {
        (self.stride as usize)
            .checked_mul(self.height as usize)
            .ok_or(ProtoError::IntegerOverflow)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPcmHeader {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub frame_count: u32,
    pub timestamp_us: u64,
}

impl AudioPcmHeader {
    pub const WIRE_SIZE: usize = 20;

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::WIRE_SIZE {
            return Err(ProtoError::Truncated {
                expected: Self::WIRE_SIZE,
                actual: buf.len(),
            });
        }
        let hdr = Self {
            sample_rate: u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            channels: u16::from_le_bytes(buf[4..6].try_into().unwrap()),
            bits_per_sample: u16::from_le_bytes(buf[6..8].try_into().unwrap()),
            frame_count: u32::from_le_bytes(buf[8..12].try_into().unwrap()),
            timestamp_us: u64::from_le_bytes(buf[12..20].try_into().unwrap()),
        };
        if hdr.channels == 0 || hdr.channels > 8 || (hdr.bits_per_sample != 16 && hdr.bits_per_sample != 32) {
            return Err(ProtoError::InvalidFrameDimensions);
        }
        Ok(hdr)
    }

    pub fn expected_pcm_bytes(&self) -> Result<usize, ProtoError> {
        let bytes_per_sample = (self.bits_per_sample / 8) as usize;
        (self.frame_count as usize)
            .checked_mul(self.channels as usize)
            .and_then(|v| v.checked_mul(bytes_per_sample))
            .ok_or(ProtoError::IntegerOverflow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_roundtrip() {
        let hdr = FrameHeader::new(Channel::Window, MsgType::WindowFrame, 42, 1024).unwrap();
        let bytes = hdr.encode();
        let decoded = FrameHeader::decode(&bytes).unwrap();
        assert_eq!(hdr, decoded);
    }

    #[test]
    fn frame_header_rejects_bad_magic_and_oversize() {
        let mut bytes = FrameHeader::new(Channel::Control, MsgType::Ping, 1, 0)
            .unwrap()
            .encode();
        bytes[0] = 0x00;
        assert!(matches!(FrameHeader::decode(&bytes), Err(ProtoError::InvalidMagic(_))));

        let err = FrameHeader::new(Channel::Window, MsgType::WindowFrame, 1, WSM_MAX_PAYLOAD_SIZE + 1);
        assert!(matches!(err, Err(ProtoError::PayloadTooLarge(_))));
    }

    #[test]
    fn window_frame_rejects_dirty_rect_overflow_and_small_stride() {
        let mut buf = [0u8; WindowFrameHeader::WIRE_SIZE];
        buf[8..12].copy_from_slice(&100u32.to_le_bytes()); // width
        buf[12..16].copy_from_slice(&100u32.to_le_bytes()); // height
        buf[16..20].copy_from_slice(&400u32.to_le_bytes()); // stride
        // dirty_x = u32::MAX - 5, dirty_w = 10 -> wraps in unchecked u32 addition!
        buf[24..28].copy_from_slice(&(u32::MAX - 5).to_le_bytes());
        buf[32..36].copy_from_slice(&10u32.to_le_bytes());
        assert_eq!(WindowFrameHeader::decode(&buf), Err(ProtoError::IntegerOverflow));

        // Valid dirty rect, but stride < width * 4
        buf[24..28].copy_from_slice(&0u32.to_le_bytes());
        buf[32..36].copy_from_slice(&50u32.to_le_bytes());
        buf[16..20].copy_from_slice(&200u32.to_le_bytes());
        assert_eq!(WindowFrameHeader::decode(&buf), Err(ProtoError::InvalidFrameDimensions));
    }
}
