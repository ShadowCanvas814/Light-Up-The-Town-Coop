//! 4-byte wire framing, LZ4 compression, and 64 KiB chunking via `ChunkAssembler`.

use crate::types::TransportError;
use lutt_protocol::messages::NetMessage;
use lutt_protocol::wire::{
    frame_flags, split_blob_chunks, Channel, ChunkAssembler, FrameHeader, WireError,
    CHUNK_PAYLOAD_BYTES, FRAME_HEADER_LEN, MAX_WIRE_MESSAGE_BYTES,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// Chunk subheader size inside a `frame_flags::CHUNKED` frame:
/// `[transfer_id: u32 LE][chunk_index: u16 LE][total_chunks: u16 LE]`.
pub const CHUNK_SUBHEADER_LEN: usize = 8;

/// Maximum uncompressed payload accepted from a single message or reassembled transfer (16 MiB).
pub const MAX_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;

/// Maximum aggregate buffered chunk bytes across all pending transfers in an `InboundChunkRouter` (32 MiB).
pub const MAX_ROUTER_BUFFERED_BYTES: usize = 32 * 1024 * 1024;

/// Safe single-frame wire cap leaving headroom below Steamworks' 512 KiB GNS ceiling (`GNS 10f2446`).
pub const SAFE_MAX_WIRE_MESSAGE_BYTES: usize = 480 * 1024;

const EFFECTIVE_MAX_WIRE_BYTES: usize = if MAX_WIRE_MESSAGE_BYTES < SAFE_MAX_WIRE_MESSAGE_BYTES {
    MAX_WIRE_MESSAGE_BYTES
} else {
    SAFE_MAX_WIRE_MESSAGE_BYTES
};

/// Maximum chunks permitted in a single reassembled transfer (256 * 64 KiB = 16 MiB).
pub const MAX_CHUNKS_PER_TRANSFER: u16 = 256;

/// Minimum payload length before opportunistic LZ4 compression is attempted.
const LZ4_COMPRESS_THRESHOLD: usize = 1024;

/// Stale incomplete chunk transfers are evicted after this duration.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum simultaneous in-flight chunk assemblies per router.
const MAX_ACTIVE_TRANSFERS: usize = 64;

static NEXT_TRANSFER_ID: AtomicU32 = AtomicU32::new(1);

/// Allocates a monotonically increasing non-zero chunk transfer ID.
pub fn next_transfer_id() -> u32 {
    let id = NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        NEXT_TRANSFER_ID.fetch_add(1, Ordering::Relaxed)
    } else {
        id
    }
}

/// Encodes a `NetMessage` into one or more 4-byte-framed wire packets.
///
/// Messages exceeding `CHUNK_PAYLOAD_BYTES` (64 KiB) after optional LZ4 compression
/// are split into `<= 64 KiB` frames carrying `frame_flags::CHUNKED` and reassembled
/// on receipt via `lutt_protocol::wire::ChunkAssembler`.
pub fn encode_framed_message(msg: &NetMessage) -> Result<(Channel, Vec<Vec<u8>>), TransportError> {
    let channel = msg.default_channel();
    let frames = encode_framed_message_on(msg, channel, CHUNK_PAYLOAD_BYTES)?;
    Ok((channel, frames))
}

/// Encodes a `NetMessage` on an explicit `Channel` with a configurable chunk size.
pub fn encode_framed_message_on(
    msg: &NetMessage,
    channel: Channel,
    max_chunk_bytes: usize,
) -> Result<Vec<Vec<u8>>, TransportError> {
    let raw = postcard::to_allocvec(msg).map_err(|e| WireError::Postcard(e.to_string()))?;
    let (body, compressed_flag) = maybe_lz4_compress(&raw);
    let msg_type = msg.msg_type_id();
    let chunk_limit = max_chunk_bytes.clamp(
        64,
        EFFECTIVE_MAX_WIRE_BYTES - FRAME_HEADER_LEN - CHUNK_SUBHEADER_LEN,
    );

    if body.len() <= chunk_limit && FRAME_HEADER_LEN + body.len() <= EFFECTIVE_MAX_WIRE_BYTES {
        let header = FrameHeader {
            channel,
            msg_type,
            flags: compressed_flag,
        };
        let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + body.len());
        frame.extend_from_slice(&header.to_bytes());
        frame.extend_from_slice(&body);
        return Ok(vec![frame]);
    }

    let chunks = split_blob_chunks(&body, chunk_limit);
    if chunks.len() > MAX_CHUNKS_PER_TRANSFER as usize {
        return Err(TransportError::Wire(WireError::MessageTooLarge(body.len())));
    }
    let total = chunks.len() as u16;
    let transfer_id = next_transfer_id();
    let mut frames = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.into_iter().enumerate() {
        let idx_u16 = idx as u16;
        let mut flags = frame_flags::CHUNKED | compressed_flag;
        if idx_u16 + 1 == total {
            flags |= frame_flags::FINAL_CHUNK;
        }
        let header = FrameHeader {
            channel,
            msg_type,
            flags,
        };
        let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + CHUNK_SUBHEADER_LEN + chunk.len());
        frame.extend_from_slice(&header.to_bytes());
        frame.extend_from_slice(&transfer_id.to_le_bytes());
        frame.extend_from_slice(&idx_u16.to_le_bytes());
        frame.extend_from_slice(&total.to_le_bytes());
        frame.extend_from_slice(&chunk);
        frames.push(frame);
    }
    Ok(frames)
}

/// Compresses a raw payload with LZ4 (prepended uncompressed size) when beneficial.
fn maybe_lz4_compress(raw: &[u8]) -> (Vec<u8>, u16) {
    if raw.len() < LZ4_COMPRESS_THRESHOLD {
        return (raw.to_vec(), frame_flags::NONE);
    }
    let compressed = lz4_flex::compress_prepend_size(raw);
    if compressed.len() < raw.len() {
        (compressed, frame_flags::COMPRESSED)
    } else {
        (raw.to_vec(), frame_flags::NONE)
    }
}

/// Compresses an arbitrary binary blob with LZ4 and splits it into 64 KiB chunks.
pub fn compress_and_chunk_blob(blob: &[u8], max_chunk_bytes: usize) -> Vec<Vec<u8>> {
    let compressed = lz4_flex::compress_prepend_size(blob);
    split_blob_chunks(&compressed, max_chunk_bytes.max(1))
}

/// Decompresses an LZ4 size-prefixed blob with a safety upper bound.
pub fn decompress_blob(compressed: &[u8]) -> Result<Vec<u8>, TransportError> {
    if compressed.len() < 4 {
        return Err(TransportError::Compression(
            "truncated LZ4 size header".into(),
        ));
    }
    let expected = u32::from_le_bytes([compressed[0], compressed[1], compressed[2], compressed[3]]) as usize;
    if expected > MAX_DECOMPRESSED_BYTES {
        return Err(TransportError::Compression(format!(
            "LZ4 payload {expected} exceeds safety limit {MAX_DECOMPRESSED_BYTES}"
        )));
    }
    lz4_flex::decompress_size_prepended(compressed)
        .map_err(|e| TransportError::Compression(e.to_string()))
}

struct PendingAssembly {
    header: FrameHeader,
    total_chunks: u16,
    buffered_bytes: usize,
    chunk_lens: HashMap<u16, usize>,
    assembler: ChunkAssembler,
    updated_at: Instant,
    last_seq: u64,
}

/// Reassembles framed single-packet and 64 KiB chunked LZ4 messages for a peer.
#[derive(Default)]
pub struct InboundChunkRouter {
    pending: HashMap<u32, PendingAssembly>,
    total_buffered_bytes: usize,
    touch_seq: u64,
}

impl InboundChunkRouter {
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
            total_buffered_bytes: 0,
            touch_seq: 0,
        }
    }

    /// Feeds one 4-byte-framed wire packet; returns `Ok(Some((channel, msg)))` once complete.
    pub fn push_frame(&mut self, frame: &[u8]) -> Result<Option<(Channel, NetMessage)>, TransportError> {
        if frame.len() > EFFECTIVE_MAX_WIRE_BYTES {
            return Err(TransportError::Wire(WireError::MessageTooLarge(frame.len())));
        }
        let header = FrameHeader::from_bytes(frame)?;
        let body = &frame[FRAME_HEADER_LEN..];

        if (header.flags & frame_flags::CHUNKED) == 0 {
            let msg = decode_body(header, body)?;
            return Ok(Some((header.channel, msg)));
        }

        if body.len() < CHUNK_SUBHEADER_LEN {
            return Err(TransportError::Wire(WireError::TruncatedFrame));
        }
        let transfer_id = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
        let chunk_index = u16::from_le_bytes([body[4], body[5]]);
        let total_chunks = u16::from_le_bytes([body[6], body[7]]);
        if total_chunks == 0
            || total_chunks > MAX_CHUNKS_PER_TRANSFER
            || chunk_index >= total_chunks
        {
            return Err(TransportError::Wire(WireError::InvalidChunk {
                index: chunk_index,
                total: total_chunks,
            }));
        }
        let chunk_data = &body[CHUNK_SUBHEADER_LEN..];

        self.evict_stale();
        let (is_existing, prev_len) = if let Some(existing) = self.pending.get(&transfer_id) {
            let expected_flags = existing.header.flags & !frame_flags::FINAL_CHUNK;
            let incoming_flags = header.flags & !frame_flags::FINAL_CHUNK;
            if existing.header.channel != header.channel
                || existing.header.msg_type != header.msg_type
                || expected_flags != incoming_flags
                || existing.total_chunks != total_chunks
            {
                return Err(TransportError::Wire(WireError::InvalidChunk {
                    index: chunk_index,
                    total: total_chunks,
                }));
            }
            let prev = existing.chunk_lens.get(&chunk_index).copied().unwrap_or(0);
            let new_total = existing
                .buffered_bytes
                .saturating_sub(prev)
                .saturating_add(chunk_data.len());
            if new_total > MAX_DECOMPRESSED_BYTES {
                self.remove_pending(transfer_id);
                return Err(TransportError::Wire(WireError::MessageTooLarge(new_total)));
            }
            (true, prev)
        } else {
            if chunk_data.len() > MAX_DECOMPRESSED_BYTES {
                return Err(TransportError::Wire(WireError::MessageTooLarge(
                    chunk_data.len(),
                )));
            }
            if self.pending.len() >= MAX_ACTIVE_TRANSFERS {
                self.evict_oldest_except(None);
            }
            (false, 0)
        };

        let net_increase = chunk_data.len().saturating_sub(prev_len);
        while self.total_buffered_bytes.saturating_add(net_increase) > MAX_ROUTER_BUFFERED_BYTES {
            if !self.evict_oldest_except(Some(transfer_id)) {
                return Err(TransportError::Wire(WireError::MessageTooLarge(
                    self.total_buffered_bytes.saturating_add(net_increase),
                )));
            }
        }

        if !is_existing {
            let assembler = ChunkAssembler::new(transfer_id, total_chunks)?;
            self.touch_seq = self.touch_seq.wrapping_add(1);
            let seq = self.touch_seq;
            self.pending.insert(
                transfer_id,
                PendingAssembly {
                    header,
                    total_chunks,
                    buffered_bytes: 0,
                    chunk_lens: HashMap::new(),
                    assembler,
                    updated_at: Instant::now(),
                    last_seq: seq,
                },
            );
        }

        let complete = {
            let entry = self.pending.get_mut(&transfer_id).expect("transfer present");
            match entry.assembler.push(chunk_index, chunk_data.to_vec()) {
                Ok(done) => {
                    let old_len = entry.chunk_lens.insert(chunk_index, chunk_data.len()).unwrap_or(0);
                    entry.buffered_bytes = entry
                        .buffered_bytes
                        .saturating_sub(old_len)
                        .saturating_add(chunk_data.len());
                    self.total_buffered_bytes = self
                        .total_buffered_bytes
                        .saturating_sub(old_len)
                        .saturating_add(chunk_data.len());
                    self.touch_seq = self.touch_seq.wrapping_add(1);
                    entry.updated_at = Instant::now();
                    entry.last_seq = self.touch_seq;
                    done
                }
                Err(e) => {
                    if !is_existing {
                        self.remove_pending(transfer_id);
                    }
                    return Err(e.into());
                }
            }
        };

        if !complete {
            return Ok(None);
        }

        let finished = self.remove_pending(transfer_id).expect("transfer present");
        let assembled = finished
            .assembler
            .finish()
            .ok_or(TransportError::Wire(WireError::TruncatedFrame))?;
        let msg = decode_body(finished.header, &assembled)?;
        Ok(Some((finished.header.channel, msg)))
    }

    pub fn active_transfers(&self) -> usize {
        self.pending.len()
    }

    /// Current aggregate buffered chunk bytes across all pending transfers.
    pub fn total_buffered_bytes(&self) -> usize {
        self.total_buffered_bytes
    }

    fn remove_pending(&mut self, transfer_id: u32) -> Option<PendingAssembly> {
        let removed = self.pending.remove(&transfer_id)?;
        self.total_buffered_bytes = self
            .total_buffered_bytes
            .saturating_sub(removed.buffered_bytes);
        Some(removed)
    }

    fn evict_oldest_except(&mut self, exclude: Option<u32>) -> bool {
        let oldest_id = self
            .pending
            .iter()
            .filter(|(&id, _)| Some(id) != exclude)
            .min_by_key(|(_, entry)| (entry.updated_at, entry.last_seq))
            .map(|(&id, _)| id);
        if let Some(id) = oldest_id {
            self.remove_pending(id);
            true
        } else {
            false
        }
    }

    fn evict_stale(&mut self) {
        let now = Instant::now();
        let stale: Vec<u32> = self
            .pending
            .iter()
            .filter(|(_, entry)| now.duration_since(entry.updated_at) >= TRANSFER_TIMEOUT)
            .map(|(&id, _)| id)
            .collect();
        for id in stale {
            self.remove_pending(id);
        }
    }
}

fn decode_body(header: FrameHeader, body: &[u8]) -> Result<NetMessage, TransportError> {
    let decoded_bytes: Vec<u8>;
    let slice = if (header.flags & frame_flags::COMPRESSED) != 0 {
        decoded_bytes = decompress_blob(body)?;
        &decoded_bytes
    } else {
        body
    };
    let msg: NetMessage =
        postcard::from_bytes(slice).map_err(|e| WireError::Postcard(e.to_string()))?;
    let actual_id = msg.msg_type_id();
    if header.msg_type != actual_id {
        return Err(TransportError::Wire(WireError::MsgTypeMismatch {
            header: header.msg_type,
            decoded: actual_id,
        }));
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_large_incompressible_message_via_chunk_assembler() {
        // Deterministic pseudo-random 192 KiB payload so LZ4 cannot shrink it under 64 KiB.
        let mut blob = Vec::with_capacity(192 * 1024);
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..(192 * 1024) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            blob.push((state & 0xFF) as u8);
        }
        let msg = NetMessage::SaveBundleChunk {
            transfer_id: 42,
            campaign_id: "camp_01".into(),
            file_name: "bundle.zst".into(),
            chunk_index: 0,
            total_chunks: 1,
            compressed_bytes: blob.clone(),
        };
        let (ch, frames) = encode_framed_message(&msg).unwrap();
        assert_eq!(ch, Channel::Reliable);
        assert!(frames.len() >= 3, "expected >=3 64 KiB chunks, got {}", frames.len());

        let mut router = InboundChunkRouter::new();
        // Feed out of order to verify ChunkAssembler handles reordering.
        let mut out = None;
        for frame in frames.into_iter().rev() {
            if let Some(decoded) = router.push_frame(&frame).unwrap() {
                out = Some(decoded);
            }
        }
        let (rx_ch, rx_msg) = out.expect("reassembled message");
        assert_eq!(rx_ch, Channel::Reliable);
        assert_eq!(rx_msg, msg);
        assert_eq!(router.active_transfers(), 0);
    }

    #[test]
    fn compresses_compressible_payload_and_blocks_decompression_bomb() {
        let compressible = vec![b'L'; 160 * 1024];
        let msg = NetMessage::ZoneSnapshotChunk {
            transfer_id: 7,
            chunk_index: 0,
            data: compressible,
        };
        let (_ch, frames) = encode_framed_message(&msg).unwrap();
        assert_eq!(frames.len(), 1, "160 KiB repetitive payload compresses into 1 LZ4 frame");
        let hdr = FrameHeader::from_bytes(&frames[0]).unwrap();
        assert_ne!(hdr.flags & frame_flags::COMPRESSED, 0);

        let mut router = InboundChunkRouter::new();
        let (_, decoded) = router.push_frame(&frames[0]).unwrap().unwrap();
        assert_eq!(decoded, msg);

        // Claim 64 MiB uncompressed size -> rejected before allocation.
        let bomb_len = (64 * 1024 * 1024u32).to_le_bytes();
        let mut bomb = Vec::from(bomb_len);
        bomb.extend_from_slice(&[0u8; 16]);
        assert!(decompress_blob(&bomb).is_err());
    }

    #[test]
    fn router_enforces_32mib_aggregate_cap_and_480kib_wire_ceiling() {
        // 1. Passing max_chunk_bytes = 512 KiB clamps emitted wire frames <= 480 KiB (GNS 10f2446 safe).
        let mut blob = vec![0u8; 600 * 1024];
        let mut s: u64 = 0xD1B5_4A32_D192_ED03;
        for b in &mut blob {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            *b = (s & 0xFF) as u8;
        }
        let msg = NetMessage::SaveBundleChunk {
            transfer_id: 99,
            campaign_id: "c1".into(),
            file_name: "b.zst".into(),
            chunk_index: 0,
            total_chunks: 1,
            compressed_bytes: blob,
        };
        let frames = encode_framed_message_on(&msg, Channel::Reliable, 512 * 1024).unwrap();
        assert!(frames.len() >= 2);
        for f in &frames {
            assert!(
                f.len() <= SAFE_MAX_WIRE_MESSAGE_BYTES,
                "frame {} exceeded 480 KiB safe wire ceiling",
                f.len()
            );
        }

        // Single frame strictly over 480 KiB must be rejected by push_frame.
        let mut router = InboundChunkRouter::new();
        let oversized = vec![0u8; SAFE_MAX_WIRE_MESSAGE_BYTES + 1];
        assert!(router.push_frame(&oversized).is_err());

        // 2. 30 concurrent incomplete 2 MiB transfers (60 MiB attempted) stay strictly <= 32 MiB.
        let hdr = FrameHeader {
            channel: Channel::Reliable,
            msg_type: 1,
            flags: frame_flags::CHUNKED,
        };
        let chunk_payload = vec![0x7Eu8; 256 * 1024]; // 256 KiB per chunk (< 480 KiB)
        for tid in 1u32..=30 {
            for idx in 0u16..8 {
                let mut f = Vec::with_capacity(FRAME_HEADER_LEN + CHUNK_SUBHEADER_LEN + chunk_payload.len());
                f.extend_from_slice(&hdr.to_bytes());
                f.extend_from_slice(&tid.to_le_bytes());
                f.extend_from_slice(&idx.to_le_bytes());
                f.extend_from_slice(&9u16.to_le_bytes()); // keep incomplete (total=9)
                f.extend_from_slice(&chunk_payload);
                assert!(router.push_frame(&f).unwrap().is_none());
                assert!(
                    router.total_buffered_bytes() <= MAX_ROUTER_BUFFERED_BYTES,
                    "aggregate RAM {} exceeded 32 MiB cap!",
                    router.total_buffered_bytes()
                );
            }
        }
        assert!(router.total_buffered_bytes() <= MAX_ROUTER_BUFFERED_BYTES);
        assert!(router.active_transfers() <= 16);

        // Completing a real chunked message returns its buffered bytes cleanly.
        let before = router.total_buffered_bytes();
        let mut out = None;
        for f in frames {
            if let Some(decoded) = router.push_frame(&f).unwrap() {
                out = Some(decoded);
            }
        }
        assert!(out.is_some());
        assert!(router.total_buffered_bytes() <= before);
    }
}
