//! Ultra-lean shared binary wire protocol for `screen_go`.
//!
//! Designed for both the Fedora Wayland host (Rust) and the low-spec 3 GB RAM
//! LineageOS tablet client (Rust NDK core). Zero heap allocations on fixed
//! packet paths, explicit little-endian framing, zero floats on the wire.

pub mod input;
pub mod qoi;

pub const PROTOCOL_VERSION: u8 = 1;
pub const MAGIC: u8 = 0x53; // 'S'
pub const HEADER_LEN: usize = 16;
pub const MAX_PAYLOAD_LEN: usize = 4 * 1024 * 1024; // 4 MiB safety cap
pub const DEFAULT_PORT: u16 = 7777;

/// Capability flags negotiated in `Hello` / `HelloAck`.
pub mod caps {
    pub const CODEC_RAW_BGRX: u32 = 1 << 0;
    pub const CODEC_QOI_RGB: u32 = 1 << 1;
    pub const CODEC_H264_BASELINE: u32 = 1 << 2;
    pub const CODEC_VAAPI_HW: u32 = 1 << 3;
    pub const FEAT_CURSOR_SPLIT: u32 = 1 << 8;
    pub const FEAT_DIRTY_RECTS: u32 = 1 << 9;
    pub const FEAT_EXTEND_DISPLAY: u32 = 1 << 10;
    pub const FEAT_INPUT_TOUCH: u32 = 1 << 11;
    pub const FEAT_INPUT_STYLUS: u32 = 1 << 12;
    pub const FEAT_AUDIO_PCM: u32 = 1 << 13;
    pub const FEAT_AUDIO_OPUS: u32 = 1 << 14;
}

/// Header flags (single byte).
pub mod flags {
    pub const NONE: u8 = 0;
    pub const KEYFRAME: u8 = 1 << 0;
    pub const LAST_SLICE: u8 = 1 << 1;
    pub const IDLE_REFRESH: u8 = 1 << 2;
    pub const WIRED_USB: u8 = 1 << 3;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MsgType {
    Hello = 0x01,
    HelloAck = 0x02,
    Control = 0x03,
    Ping = 0x04,
    Pong = 0x05,
    DirtyRect = 0x10,
    H264Slice = 0x11,
    CursorMove = 0x20,
    CursorShape = 0x21,
    InputEvent = 0x30,
    AudioFrame = 0x40,
}

impl MsgType {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0x01 => Ok(Self::Hello),
            0x02 => Ok(Self::HelloAck),
            0x03 => Ok(Self::Control),
            0x04 => Ok(Self::Ping),
            0x05 => Ok(Self::Pong),
            0x10 => Ok(Self::DirtyRect),
            0x11 => Ok(Self::H264Slice),
            0x20 => Ok(Self::CursorMove),
            0x21 => Ok(Self::CursorShape),
            0x30 => Ok(Self::InputEvent),
            0x40 => Ok(Self::AudioFrame),
            _ => Err(ProtoError::UnknownMsgType(v)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RectEncoding {
    RawBgrx = 0,
    QoiRgb = 1,
}

impl RectEncoding {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::RawBgrx),
            1 => Ok(Self::QoiRgb),
            _ => Err(ProtoError::InvalidPayload("unknown rect encoding")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StreamMode {
    Mirror = 0,
    Extend = 1,
    PadOnly = 2,
}

impl StreamMode {
    pub fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Mirror),
            1 => Ok(Self::Extend),
            2 => Ok(Self::PadOnly),
            _ => Err(ProtoError::InvalidPayload("unknown stream mode")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ControlCmd {
    SetMode = 1,
    Pause = 2,
    Resume = 3,
    RequestKeyframe = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtoError {
    BufferTooShort,
    BadMagic(u8),
    BadVersion(u8),
    UnknownMsgType(u8),
    PayloadTooLarge(usize),
    InvalidPayload(&'static str),
}

impl core::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BufferTooShort => write!(f, "buffer too short"),
            Self::BadMagic(m) => write!(f, "bad magic byte: 0x{m:02x}"),
            Self::BadVersion(v) => write!(f, "unsupported protocol version: {v}"),
            Self::UnknownMsgType(t) => write!(f, "unknown message type: 0x{t:02x}"),
            Self::PayloadTooLarge(n) => write!(f, "payload too large: {n} bytes"),
            Self::InvalidPayload(s) => write!(f, "invalid payload: {s}"),
        }
    }
}

impl std::error::Error for ProtoError {}

/// Fixed 16-byte wire header (little-endian).
///
/// Layout:
/// - `[0]`      `magic` (0x53)
/// - `[1]`      `version` (1)
/// - `[2]`      `msg_type`
/// - `[3]`      `flags`
/// - `[4..8]`   `seq` (u32 LE)
/// - `[8..12]`  `timestamp_us` (u32 LE wrapping microsecond clock)
/// - `[12..16]` `payload_len` (u32 LE)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub msg_type: MsgType,
    pub flags: u8,
    pub seq: u32,
    pub timestamp_us: u32,
    pub payload_len: u32,
}

impl PacketHeader {
    #[inline]
    pub fn new(msg_type: MsgType, flags: u8, seq: u32, timestamp_us: u32, payload_len: u32) -> Self {
        Self {
            msg_type,
            flags,
            seq,
            timestamp_us,
            payload_len,
        }
    }

    #[inline]
    pub fn encode(&self, out: &mut [u8; HEADER_LEN]) {
        out[0] = MAGIC;
        out[1] = PROTOCOL_VERSION;
        out[2] = self.msg_type as u8;
        out[3] = self.flags;
        out[4..8].copy_from_slice(&self.seq.to_le_bytes());
        out[8..12].copy_from_slice(&self.timestamp_us.to_le_bytes());
        out[12..16].copy_from_slice(&self.payload_len.to_le_bytes());
    }

    #[inline]
    pub fn decode(buf: &[u8; HEADER_LEN]) -> Result<Self, ProtoError> {
        if buf[0] != MAGIC {
            return Err(ProtoError::BadMagic(buf[0]));
        }
        if buf[1] != PROTOCOL_VERSION {
            return Err(ProtoError::BadVersion(buf[1]));
        }
        let msg_type = MsgType::from_u8(buf[2])?;
        let flags = buf[3];
        let seq = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let timestamp_us = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
        let payload_len = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        if payload_len as usize > MAX_PAYLOAD_LEN {
            return Err(ProtoError::PayloadTooLarge(payload_len as usize));
        }
        Ok(Self {
            msg_type,
            flags,
            seq,
            timestamp_us,
            payload_len,
        })
    }
}

/// Handshake payload (16 bytes), used for both `Hello` and `HelloAck`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloPayload {
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub mode: StreamMode,
    pub reserved: u8,
    pub caps: u32,
    pub max_packet: u32,
}

impl HelloPayload {
    pub const LEN: usize = 16;

    pub fn encode(&self, out: &mut [u8; Self::LEN]) {
        out[0..2].copy_from_slice(&self.width.to_le_bytes());
        out[2..4].copy_from_slice(&self.height.to_le_bytes());
        out[4..6].copy_from_slice(&self.fps.to_le_bytes());
        out[6] = self.mode as u8;
        out[7] = self.reserved;
        out[8..12].copy_from_slice(&self.caps.to_le_bytes());
        out[12..16].copy_from_slice(&self.max_packet.to_le_bytes());
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::LEN {
            return Err(ProtoError::BufferTooShort);
        }
        Ok(Self {
            width: u16::from_le_bytes([buf[0], buf[1]]),
            height: u16::from_le_bytes([buf[2], buf[3]]),
            fps: u16::from_le_bytes([buf[4], buf[5]]),
            mode: StreamMode::from_u8(buf[6])?,
            reserved: buf[7],
            caps: u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]),
            max_packet: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
        })
    }
}

/// Dirty-rectangle header preceding compressed pixel bytes (12 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRectHeader {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub encoding: RectEncoding,
    pub reserved: [u8; 3],
}

impl DirtyRectHeader {
    pub const LEN: usize = 12;

    pub fn encode(&self, out: &mut [u8; Self::LEN]) {
        out[0..2].copy_from_slice(&self.x.to_le_bytes());
        out[2..4].copy_from_slice(&self.y.to_le_bytes());
        out[4..6].copy_from_slice(&self.w.to_le_bytes());
        out[6..8].copy_from_slice(&self.h.to_le_bytes());
        out[8] = self.encoding as u8;
        out[9..12].copy_from_slice(&self.reserved);
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::LEN {
            return Err(ProtoError::BufferTooShort);
        }
        Ok(Self {
            x: u16::from_le_bytes([buf[0], buf[1]]),
            y: u16::from_le_bytes([buf[2], buf[3]]),
            w: u16::from_le_bytes([buf[4], buf[5]]),
            h: u16::from_le_bytes([buf[6], buf[7]]),
            encoding: RectEncoding::from_u8(buf[8])?,
            reserved: [buf[9], buf[10], buf[11]],
        })
    }
}

/// Latency ping/pong payload (8 bytes: monotonic sender timestamp in microseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingPayload {
    pub client_ts_us: u64,
}

impl PingPayload {
    pub const LEN: usize = 8;

    #[inline]
    pub fn encode(&self, out: &mut [u8; Self::LEN]) {
        out.copy_from_slice(&self.client_ts_us.to_le_bytes());
    }

    #[inline]
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::LEN {
            return Err(ProtoError::BufferTooShort);
        }
        Ok(Self {
            client_ts_us: u64::from_le_bytes([
                buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
            ]),
        })
    }
}

/// Control payload (4 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlPayload {
    pub cmd: u8,
    pub arg: u8,
    pub value: u16,
}

impl ControlPayload {
    pub const LEN: usize = 4;

    pub fn encode(&self, out: &mut [u8; Self::LEN]) {
        out[0] = self.cmd;
        out[1] = self.arg;
        out[2..4].copy_from_slice(&self.value.to_le_bytes());
    }

    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < Self::LEN {
            return Err(ProtoError::BufferTooShort);
        }
        Ok(Self {
            cmd: buf[0],
            arg: buf[1],
            value: u16::from_le_bytes([buf[2], buf[3]]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        let h = PacketHeader::new(MsgType::DirtyRect, flags::KEYFRAME | flags::WIRED_USB, 42, 123_456, 900);
        let mut buf = [0u8; HEADER_LEN];
        h.encode(&mut buf);
        let decoded = PacketHeader::decode(&buf).unwrap();
        assert_eq!(h, decoded);
    }

    #[test]
    fn header_rejects_bad_magic_and_oversized() {
        let mut buf = [0u8; HEADER_LEN];
        PacketHeader::new(MsgType::Ping, 0, 1, 2, 8).encode(&mut buf);
        buf[0] = 0xAA;
        assert_eq!(PacketHeader::decode(&buf), Err(ProtoError::BadMagic(0xAA)));

        PacketHeader::new(MsgType::DirtyRect, 0, 1, 2, (MAX_PAYLOAD_LEN + 1) as u32).encode(&mut buf);
        assert!(matches!(
            PacketHeader::decode(&buf),
            Err(ProtoError::PayloadTooLarge(_))
        ));
    }

    #[test]
    fn hello_round_trip() {
        let hello = HelloPayload {
            width: 1280,
            height: 800,
            fps: 60,
            mode: StreamMode::Extend,
            reserved: 0,
            caps: caps::CODEC_QOI_RGB | caps::FEAT_CURSOR_SPLIT | caps::FEAT_INPUT_STYLUS,
            max_packet: 1350,
        };
        let mut buf = [0u8; HelloPayload::LEN];
        hello.encode(&mut buf);
        assert_eq!(HelloPayload::decode(&buf).unwrap(), hello);
    }

    #[test]
    fn dirty_rect_header_round_trip() {
        let rect = DirtyRectHeader {
            x: 100,
            y: 250,
            w: 64,
            h: 32,
            encoding: RectEncoding::QoiRgb,
            reserved: [0; 3],
        };
        let mut buf = [0u8; DirtyRectHeader::LEN];
        rect.encode(&mut buf);
        assert_eq!(DirtyRectHeader::decode(&buf).unwrap(), rect);
    }
}
