//! Compact 4-byte wire framing (Channels 0/1/2), 64 KiB chunking, and 96-byte UDP LAN beacon.

use crate::messages::NetMessage;
use crate::PROTOCOL_VERSION;
use std::collections::BTreeMap;
use std::fmt;

/// Maximum single SteamNetworkingSockets / framed message payload (480 KiB, leaving >= 32 KiB
/// headroom below Steamworks' 512 KiB `k_cbMaxSteamNetworkingSocketsMessageSizeSend` ceiling).
pub const MAX_WIRE_MESSAGE_BYTES: usize = 480 * 1024;

/// Hard upper bound on total reassembled bytes held by a single `ChunkAssembler` (16 MiB).
pub const MAX_CHUNK_ASSEMBLY_BYTES: usize = 16 * 1024 * 1024;

/// Chunk size for large world snapshots and save bootstrap transfers (64 KiB).
pub const CHUNK_PAYLOAD_BYTES: usize = 64 * 1024;

/// Fixed 4-byte wire header size (`[channel: u8, msg_type: u8, flags: u16 LE]`).
pub const FRAME_HEADER_LEN: usize = 4;

/// Fixed size of the UDP:27778 LAN discovery beacon.
pub const LAN_BEACON_SIZE: usize = 96;

/// Magic header for UDP LAN beacons.
pub const LAN_BEACON_MAGIC: [u8; 4] = *b"LUTT";

/// Wire delivery channels matching SteamNetworkingSockets v012 send flags and UDP ARQ semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Channel {
    /// Ch 0 (`ReliableNoNagle`, Steam flag `8 | 1 = 9`): Handshake, config, votes, kicks, shops, coins.
    ReliableNoNagle = 0,
    /// Ch 1 (`Reliable`, Steam flag `8`): Decorations, outfits, dialogue cues, chunked snapshots.
    Reliable = 1,
    /// Ch 2 (`UnreliableNoDelay`, Steam flag `0 | 4 | 1 = 5`): 20-30 Hz character poses & bounce FX.
    UnreliableNoDelay = 2,
}

impl Channel {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::ReliableNoNagle),
            1 => Some(Self::Reliable),
            2 => Some(Self::UnreliableNoDelay),
            _ => None,
        }
    }

    /// SteamNetworkingSockets `nSendFlags` bitmask verified against `steam_api64.dll` v157.
    pub const fn steam_send_flags(self) -> i32 {
        match self {
            Self::ReliableNoNagle => 8 | 1,   // k_nSteamNetworkingSend_ReliableNoNagle (9)
            Self::Reliable => 8,              // k_nSteamNetworkingSend_Reliable (8)
            Self::UnreliableNoDelay => 4 | 1, // k_nSteamNetworkingSend_UnreliableNoDelay (5)
        }
    }
}

/// Bitflags carried in the 16-bit `FrameHeader::flags` field.
pub mod frame_flags {
    pub const NONE: u16 = 0;
    pub const COMPRESSED: u16 = 1 << 0;
    pub const CHUNKED: u16 = 1 << 1;
    pub const FINAL_CHUNK: u16 = 1 << 2;
}

/// 4-byte wire framing header preceding every `postcard` message payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub channel: Channel,
    pub msg_type: u8,
    pub flags: u16,
}

impl FrameHeader {
    pub fn to_bytes(self) -> [u8; FRAME_HEADER_LEN] {
        let f = self.flags.to_le_bytes();
        [self.channel as u8, self.msg_type, f[0], f[1]]
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() < FRAME_HEADER_LEN {
            return Err(WireError::TruncatedFrame);
        }
        let channel = Channel::from_u8(bytes[0]).ok_or(WireError::InvalidChannel(bytes[0]))?;
        let msg_type = bytes[1];
        let flags = u16::from_le_bytes([bytes[2], bytes[3]]);
        Ok(Self {
            channel,
            msg_type,
            flags,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    TruncatedFrame,
    InvalidChannel(u8),
    MessageTooLarge(usize),
    MsgTypeMismatch { header: u8, decoded: u8 },
    Postcard(String),
    InvalidBeaconMagic,
    InvalidChunk { index: u16, total: u16 },
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedFrame => write!(f, "wire frame shorter than 4-byte header"),
            Self::InvalidChannel(c) => write!(f, "invalid wire channel: {c}"),
            Self::MessageTooLarge(n) => write!(f, "wire message exceeds limit: {n} bytes"),
            Self::MsgTypeMismatch { header, decoded } => {
                write!(f, "header msg_type {header} != decoded {decoded}")
            }
            Self::Postcard(e) => write!(f, "postcard codec error: {e}"),
            Self::InvalidBeaconMagic => write!(f, "invalid LAN beacon magic or length"),
            Self::InvalidChunk { index, total } => {
                write!(f, "invalid chunk index {index} / total {total}")
            }
        }
    }
}

impl std::error::Error for WireError {}

/// Encodes a `NetMessage` with its 4-byte wire header on its default channel.
pub fn encode_message(msg: &NetMessage) -> Result<(Channel, Vec<u8>), WireError> {
    let ch = msg.default_channel();
    let bytes = encode_message_on(msg, ch, frame_flags::NONE)?;
    Ok((ch, bytes))
}

/// Encodes a `NetMessage` on an explicit channel and flag mask.
pub fn encode_message_on(
    msg: &NetMessage,
    channel: Channel,
    flags: u16,
) -> Result<Vec<u8>, WireError> {
    let payload = postcard::to_allocvec(msg).map_err(|e| WireError::Postcard(e.to_string()))?;
    let total = FRAME_HEADER_LEN + payload.len();
    if total > MAX_WIRE_MESSAGE_BYTES {
        return Err(WireError::MessageTooLarge(total));
    }
    let header = FrameHeader {
        channel,
        msg_type: msg.msg_type_id(),
        flags,
    };
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&header.to_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decodes a framed `NetMessage`, verifying the 4-byte header and message-type discriminant.
pub fn decode_message(bytes: &[u8]) -> Result<(FrameHeader, NetMessage), WireError> {
    if bytes.len() > MAX_WIRE_MESSAGE_BYTES {
        return Err(WireError::MessageTooLarge(bytes.len()));
    }
    let header = FrameHeader::from_bytes(bytes)?;
    let msg: NetMessage = postcard::from_bytes(&bytes[FRAME_HEADER_LEN..])
        .map_err(|e| WireError::Postcard(e.to_string()))?;
    let decoded_id = msg.msg_type_id();
    if header.msg_type != decoded_id {
        return Err(WireError::MsgTypeMismatch {
            header: header.msg_type,
            decoded: decoded_id,
        });
    }
    Ok((header, msg))
}

/// Splits an arbitrary binary blob (e.g. compressed world snapshot / save bundle)
/// into `<= max_chunk_size` chunks (`CHUNK_PAYLOAD_BYTES` default).
pub fn split_blob_chunks(blob: &[u8], max_chunk_size: usize) -> Vec<Vec<u8>> {
    let step = max_chunk_size.max(1);
    if blob.is_empty() {
        return vec![Vec::new()];
    }
    blob.chunks(step).map(|c| c.to_vec()).collect()
}

/// Reassembles out-of-order or sequential numbered binary chunks into a complete payload.
#[derive(Debug, Clone)]
pub struct ChunkAssembler {
    transfer_id: u32,
    total_chunks: u16,
    max_total_bytes: usize,
    buffered_bytes: usize,
    received: BTreeMap<u16, Vec<u8>>,
}

impl ChunkAssembler {
    pub fn new(transfer_id: u32, total_chunks: u16) -> Result<Self, WireError> {
        Self::with_max_bytes(transfer_id, total_chunks, MAX_CHUNK_ASSEMBLY_BYTES)
    }

    pub fn with_max_bytes(
        transfer_id: u32,
        total_chunks: u16,
        max_total_bytes: usize,
    ) -> Result<Self, WireError> {
        if total_chunks == 0 {
            return Err(WireError::InvalidChunk { index: 0, total: 0 });
        }
        Ok(Self {
            transfer_id,
            total_chunks,
            max_total_bytes: max_total_bytes.min(MAX_CHUNK_ASSEMBLY_BYTES),
            buffered_bytes: 0,
            received: BTreeMap::new(),
        })
    }

    pub fn transfer_id(&self) -> u32 {
        self.transfer_id
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes
    }

    pub fn push(&mut self, index: u16, data: Vec<u8>) -> Result<bool, WireError> {
        if index >= self.total_chunks {
            return Err(WireError::InvalidChunk {
                index,
                total: self.total_chunks,
            });
        }
        let prev_len = self.received.get(&index).map_or(0, Vec::len);
        let next_total = self
            .buffered_bytes
            .saturating_sub(prev_len)
            .saturating_add(data.len());
        if next_total > self.max_total_bytes {
            return Err(WireError::MessageTooLarge(next_total));
        }
        self.buffered_bytes = next_total;
        self.received.insert(index, data);
        Ok(self.is_complete())
    }

    pub fn is_complete(&self) -> bool {
        self.received.len() == self.total_chunks as usize
    }

    pub fn finish(self) -> Option<Vec<u8>> {
        if !self.is_complete() {
            return None;
        }
        let mut out = Vec::with_capacity(self.buffered_bytes);
        for (_, chunk) in self.received {
            out.extend_from_slice(&chunk);
        }
        Some(out)
    }
}

/// Fixed 96-byte UDP:27778 LAN discovery beacon broadcast by LAN hosts every 2 seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanBeacon {
    pub protocol_version: u16,
    pub game_port: u16,
    pub current_players: u8,
    pub max_players: u8,
    pub in_progress: bool,
    pub host_name: String,
    pub zone_name: String,
}

impl LanBeacon {
    /// Encodes into an exact 96-byte wire buffer:
    /// `[0..4] magic "LUTT" | [4..6] proto u16 | [6..8] port u16 | [8] cur | [9] max | [10] flags | [11] reserved | [12..56] host_name (44B UTF-8) | [56..96] zone_name (40B UTF-8)`
    pub fn encode(&self) -> [u8; LAN_BEACON_SIZE] {
        let mut buf = [0u8; LAN_BEACON_SIZE];
        buf[0..4].copy_from_slice(&LAN_BEACON_MAGIC);
        buf[4..6].copy_from_slice(&self.protocol_version.to_le_bytes());
        buf[6..8].copy_from_slice(&self.game_port.to_le_bytes());
        buf[8] = self.current_players;
        buf[9] = self.max_players;
        buf[10] = u8::from(self.in_progress);
        write_trunc_utf8(&mut buf[12..56], &self.host_name);
        write_trunc_utf8(&mut buf[56..96], &self.zone_name);
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        if bytes.len() != LAN_BEACON_SIZE || bytes[0..4] != LAN_BEACON_MAGIC {
            return Err(WireError::InvalidBeaconMagic);
        }
        Ok(Self {
            protocol_version: u16::from_le_bytes([bytes[4], bytes[5]]),
            game_port: u16::from_le_bytes([bytes[6], bytes[7]]),
            current_players: bytes[8],
            max_players: bytes[9],
            in_progress: (bytes[10] & 1) != 0,
            host_name: read_zstr_utf8(&bytes[12..56]),
            zone_name: read_zstr_utf8(&bytes[56..96]),
        })
    }

    pub fn is_compatible(&self) -> bool {
        self.protocol_version == PROTOCOL_VERSION
    }
}

fn write_trunc_utf8(dst: &mut [u8], s: &str) {
    let mut end = s.len().min(dst.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    dst[..end].copy_from_slice(&s.as_bytes()[..end]);
}

fn read_zstr_utf8(src: &[u8]) -> String {
    let len = src.iter().position(|&b| b == 0).unwrap_or(src.len());
    String::from_utf8_lossy(&src[..len]).into_owned()
}
