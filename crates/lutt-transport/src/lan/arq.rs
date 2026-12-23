//! Per-channel selective-ACK UDP ARQ (Ch0/Ch1 reliable ordered, Ch2 unreliable) and RTT tracker.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// Safe UDP slice payload size keeping encrypted datagrams well below 1280-byte IPv6/IPv4 MTU.
pub const MAX_UDP_SLICE_PAYLOAD: usize = 1120;

/// Maximum unacknowledged reliable slices in flight per channel per peer.
const MAX_IN_FLIGHT: usize = 64;

/// Maximum queued reliable slices per channel per peer before backpressure error.
pub const MAX_QUEUED_SLICES: usize = 8192;

/// Maximum queued reliable payload bytes per channel per peer before backpressure error (8 MiB).
pub const MAX_QUEUED_BYTES: usize = 8 * 1024 * 1024;

/// Maximum forward sequence lead relative to the oldest unacknowledged in-flight slice.
const MAX_TX_SEQ_SPAN: u32 = 1024;

/// Maximum forward message-ID lead relative to the oldest unacknowledged in-flight slice
/// (kept below `MAX_RX_PENDING_MESSAGES = 256` to avoid head-of-line receiver drops).
const MAX_TX_MSG_SPAN: u32 = 192;

/// Upper bound on per-slice exponential backoff RTO (2.5 seconds).
const MAX_BACKOFF_RTO: Duration = Duration::from_millis(2500);

/// Maximum out-of-order receive sequence window tracked in `rx_received_above`.
const MAX_RX_SEQ_WINDOW: u32 = 4096;

/// Maximum incomplete out-of-order messages buffered in `rx_messages`.
const MAX_RX_PENDING_MESSAGES: usize = 256;

/// Maximum forward distance accepted for incoming `msg_id` relative to `rx_next_msg_id`.
const MAX_MSG_ID_AHEAD: u32 = 1024;

/// Maximum MTU slices permitted for a single framed wire message (`MAX_WIRE_MESSAGE_BYTES / 1120 < 512`).
const MAX_SLICES_PER_MESSAGE: u16 = 512;

/// Cardinality of the non-zero sequence ring `1..=u32::MAX` (`2^32 - 1`).
const NZ_RING_MOD: u64 = u32::MAX as u64;
const NZ_RING_HALF: u32 = u32::MAX / 2;

#[inline]
fn next_nz_seq(s: u32) -> u32 {
    s.wrapping_add(1).max(1)
}

#[inline]
fn sub_nz_seq(s: u32, k: u32) -> u32 {
    if s > k {
        s - k
    } else {
        u32::MAX - (k - s)
    }
}

/// Forward modular distance from `from` to `to` in the non-zero ring `1..=u32::MAX`.
#[inline]
fn nz_fwd_dist(from: u32, to: u32) -> u32 {
    debug_assert!(from != 0 && to != 0);
    let a = (from - 1) as u64;
    let b = (to - 1) as u64;
    ((b + NZ_RING_MOD - a) % NZ_RING_MOD) as u32
}

#[inline]
fn nz_gt(a: u32, b: u32) -> bool {
    let d = nz_fwd_dist(b, a);
    d != 0 && d <= NZ_RING_HALF
}

#[inline]
fn nz_le(a: u32, b: u32) -> bool {
    a == b || nz_gt(b, a)
}

/// Reliable slice plaintext header length (29 bytes: 1ch + 4seq + 4msg + 2idx + 2tot + 4cont + 4high + 8sack).
pub const RELIABLE_HDR_LEN: usize = 29;

/// Ack-only plaintext header length (17 bytes: 1ch + 4cont + 4high + 8sack).
pub const ACK_ONLY_LEN: usize = 17;

/// Error returned when a peer's `ReliableChannel` outbound queue hits its memory/slice cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArqQueueFull {
    pub queued_slices: usize,
    pub queued_bytes: usize,
}

impl std::fmt::Display for ArqQueueFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "ARQ reliable outbound queue full ({} slices, {} bytes)",
            self.queued_slices, self.queued_bytes
        )
    }
}

impl std::error::Error for ArqQueueFull {}

/// Plaintext packet type discriminants carried in the UDP outer header.
pub mod pkt_type {
    pub const CLIENT_HELLO: u8 = 0x01;
    pub const SERVER_HELLO: u8 = 0x02;
    pub const CLIENT_FINISH: u8 = 0x03;
    pub const REJECT: u8 = 0x04;
    pub const RELIABLE_SLICE: u8 = 0x10;
    pub const UNRELIABLE: u8 = 0x11;
    pub const ACK_ONLY: u8 = 0x12;
    pub const KEEPALIVE_PING: u8 = 0x13;
    pub const KEEPALIVE_PONG: u8 = 0x14;
    pub const DISCONNECT: u8 = 0x15;
}

/// Reject reason codes sent in `pkt_type::REJECT`.
pub mod reject_code {
    pub const PROTOCOL_MISMATCH: u8 = 1;
    pub const SESSION_FULL: u8 = 2;
    pub const BANNED: u8 = 3;
}

#[derive(Debug, Clone)]
struct OutgoingSlice {
    seq: u32,
    msg_id: u32,
    slice_idx: u16,
    slice_total: u16,
    data: Vec<u8>,
    first_sent: Option<Instant>,
    last_sent: Option<Instant>,
    retransmits: u8,
}

#[derive(Debug, Clone)]
struct IncomingMessage {
    slice_total: u16,
    slices: BTreeMap<u16, Vec<u8>>,
}

/// Decoded reliable slice received from the wire.
#[derive(Debug, Clone)]
pub struct DecodedReliableSlice {
    pub channel: u8,
    pub seq: u32,
    pub msg_id: u32,
    pub slice_idx: u16,
    pub slice_total: u16,
    pub rx_contiguous: u32,
    pub rx_highest: u32,
    pub rx_ack_bits: u64,
    pub data: Vec<u8>,
}

/// Independent reliable ordered ARQ state for one channel (Ch0 or Ch1) of one peer.
pub struct ReliableChannel {
    channel_id: u8,
    next_tx_seq: u32,
    next_tx_msg_id: u32,
    queued: VecDeque<OutgoingSlice>,
    queued_bytes: usize,
    in_flight: BTreeMap<u32, OutgoingSlice>,
    rx_contiguous: u32,
    rx_highest: u32,
    rx_received_above: BTreeMap<u32, ()>,
    rx_next_msg_id: u32,
    rx_messages: BTreeMap<u32, IncomingMessage>,
    ack_dirty: bool,
}

impl ReliableChannel {
    pub fn new(channel_id: u8) -> Self {
        Self {
            channel_id,
            next_tx_seq: 1,
            next_tx_msg_id: 1,
            queued: VecDeque::new(),
            queued_bytes: 0,
            in_flight: BTreeMap::new(),
            rx_contiguous: 0,
            rx_highest: 0,
            rx_received_above: BTreeMap::new(),
            rx_next_msg_id: 1,
            rx_messages: BTreeMap::new(),
            ack_dirty: false,
        }
    }

    pub fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    pub fn queued_slices(&self) -> usize {
        self.queued.len()
    }

    /// Checks whether all `frames` fit inside the bounded outbound queue atomically.
    pub fn can_enqueue_frames(&self, frames: &[Vec<u8>]) -> bool {
        let mut add_slices = 0usize;
        let mut add_bytes = 0usize;
        for f in frames {
            let n = if f.is_empty() {
                1
            } else {
                f.len().div_ceil(MAX_UDP_SLICE_PAYLOAD)
            };
            if n > MAX_SLICES_PER_MESSAGE as usize {
                return false;
            }
            add_slices = add_slices.saturating_add(n);
            add_bytes = add_bytes.saturating_add(f.len());
        }
        self.queued.len().saturating_add(add_slices) <= MAX_QUEUED_SLICES
            && self.queued_bytes.saturating_add(add_bytes) <= MAX_QUEUED_BYTES
    }

    /// Slices a complete framed message into MTU-safe reliable slices and queues them for send.
    /// Returns `Err(ArqQueueFull)` without partial mutation if queue caps would be exceeded.
    pub fn enqueue(&mut self, frame: &[u8]) -> Result<(), ArqQueueFull> {
        let parts: Vec<&[u8]> = if frame.is_empty() {
            vec![&[]]
        } else {
            frame.chunks(MAX_UDP_SLICE_PAYLOAD).collect()
        };
        if parts.len() > MAX_SLICES_PER_MESSAGE as usize
            || self.queued.len().saturating_add(parts.len()) > MAX_QUEUED_SLICES
            || self.queued_bytes.saturating_add(frame.len()) > MAX_QUEUED_BYTES
        {
            return Err(ArqQueueFull {
                queued_slices: self.queued.len(),
                queued_bytes: self.queued_bytes,
            });
        }

        let msg_id = self.next_tx_msg_id;
        self.next_tx_msg_id = self.next_tx_msg_id.wrapping_add(1).max(1);

        let total = parts.len() as u16;
        for (idx, part) in parts.into_iter().enumerate() {
            let seq = self.next_tx_seq;
            self.next_tx_seq = self.next_tx_seq.wrapping_add(1).max(1);
            self.queued_bytes = self.queued_bytes.saturating_add(part.len());
            self.queued.push_back(OutgoingSlice {
                seq,
                msg_id,
                slice_idx: idx as u16,
                slice_total: total,
                data: part.to_vec(),
                first_sent: None,
                last_sent: None,
                retransmits: 0,
            });
        }
        Ok(())
    }

    fn oldest_in_flight_anchors(&self) -> Option<(u32, u32)> {
        let mut iter = self.in_flight.values();
        let first = iter.next()?;
        let mut oldest_seq = first.seq;
        let mut oldest_msg = first.msg_id;
        for s in iter {
            if nz_gt(oldest_seq, s.seq) {
                oldest_seq = s.seq;
            }
            if nz_gt(oldest_msg, s.msg_id) {
                oldest_msg = s.msg_id;
            }
        }
        Some((oldest_seq, oldest_msg))
    }

    /// Collects plaintext `ReliableSlice` payloads ready to transmit or retransmit.
    pub fn collect_outgoing(&mut self, rto: Duration, max_packets: usize) -> Vec<Vec<u8>> {
        let now = Instant::now();
        let mut out = Vec::new();

        // Fill window from queued slices while keeping seq/msg lead inside receiver windows.
        while self.in_flight.len() < MAX_IN_FLIGHT {
            let Some(front) = self.queued.front() else {
                break;
            };
            if let Some((oldest_seq, oldest_msg)) = self.oldest_in_flight_anchors() {
                if nz_fwd_dist(oldest_seq, front.seq) >= MAX_TX_SEQ_SPAN
                    || nz_fwd_dist(oldest_msg, front.msg_id) >= MAX_TX_MSG_SPAN
                {
                    break;
                }
            }
            let slice = self.queued.pop_front().expect("front present");
            self.queued_bytes = self.queued_bytes.saturating_sub(slice.data.len());
            self.in_flight.insert(slice.seq, slice);
        }

        let (rx_cont, rx_high, rx_bits) = self.ack_state();
        for slice in self.in_flight.values_mut() {
            if out.len() >= max_packets {
                break;
            }
            let (due, is_retransmit) = match slice.last_sent {
                None => (true, false),
                Some(t) => {
                    let shift = (slice.retransmits.min(4)) as u32;
                    let slice_rto = rto.saturating_mul(1u32 << shift).min(MAX_BACKOFF_RTO);
                    (now.duration_since(t) >= slice_rto, true)
                }
            };
            if due {
                if slice.first_sent.is_none() {
                    slice.first_sent = Some(now);
                }
                slice.last_sent = Some(now);
                if is_retransmit {
                    slice.retransmits = slice.retransmits.saturating_add(1);
                }
                out.push(encode_reliable_slice(
                    self.channel_id,
                    slice,
                    rx_cont,
                    rx_high,
                    rx_bits,
                ));
                self.ack_dirty = false;
            }
        }
        out
    }

    /// Emits an `AckOnly` plaintext payload if we received slices without piggybacking an ACK.
    pub fn take_ack_only(&mut self) -> Option<Vec<u8>> {
        if !self.ack_dirty {
            return None;
        }
        self.ack_dirty = false;
        let (rx_cont, rx_high, rx_bits) = self.ack_state();
        let mut buf = Vec::with_capacity(ACK_ONLY_LEN);
        buf.push(self.channel_id);
        buf.extend_from_slice(&rx_cont.to_le_bytes());
        buf.extend_from_slice(&rx_high.to_le_bytes());
        buf.extend_from_slice(&rx_bits.to_le_bytes());
        Some(buf)
    }

    /// Applies an incoming 64-bit SACK block (`rx_contiguous`, `rx_highest`, `rx_ack_bits`).
    pub fn process_ack(&mut self, rx_contiguous: u32, rx_highest: u32, rx_ack_bits: u64) {
        let _ = self.process_ack_sample_rtt(rx_contiguous, rx_highest, rx_ack_bits);
    }

    /// Applies an incoming 64-bit SACK block and returns an unambiguous first-transmission
    /// RTT sample in milliseconds (Karn's algorithm) if any non-retransmitted slice was ACKed.
    pub fn process_ack_sample_rtt(
        &mut self,
        rx_contiguous: u32,
        rx_highest: u32,
        rx_ack_bits: u64,
    ) -> Option<u64> {
        let now = Instant::now();
        let mut rtt_sample_ms: Option<u64> = None;
        self.in_flight.retain(|&seq, slice| {
            let acked = (rx_contiguous != 0 && nz_le(seq, rx_contiguous))
                || (rx_highest != 0
                    && (seq == rx_highest
                        || (nz_gt(rx_highest, seq) && {
                            let diff = nz_fwd_dist(seq, rx_highest);
                            (1..=64).contains(&diff)
                                && (rx_ack_bits & (1u64 << (diff - 1))) != 0
                        })));
            if acked {
                if slice.retransmits == 0 {
                    if let Some(sent_at) = slice.first_sent {
                        let sample = now.duration_since(sent_at).as_millis() as u64;
                        rtt_sample_ms = Some(sample);
                    }
                }
                false
            } else {
                true
            }
        });
        rtt_sample_ms
    }

    /// Processes an incoming `DecodedReliableSlice` and returns any newly completed messages in order.
    pub fn on_slice(&mut self, s: DecodedReliableSlice) -> Vec<Vec<u8>> {
        self.on_slice_sample_rtt(s).0
    }

    /// Processes an incoming `DecodedReliableSlice`, returning completed messages and an optional
    /// Karn's-algorithm RTT sample from the piggybacked ACK block.
    pub fn on_slice_sample_rtt(
        &mut self,
        s: DecodedReliableSlice,
    ) -> (Vec<Vec<u8>>, Option<u64>) {
        let rtt_sample = self.process_ack_sample_rtt(s.rx_contiguous, s.rx_highest, s.rx_ack_bits);

        if s.seq == 0
            || s.msg_id == 0
            || s.slice_total == 0
            || s.slice_total > MAX_SLICES_PER_MESSAGE
            || s.slice_idx >= s.slice_total
        {
            return (Vec::new(), rtt_sample);
        }
        if let Some(existing) = self.rx_messages.get(&s.msg_id) {
            if s.slice_total != existing.slice_total || s.slice_idx >= existing.slice_total {
                return (Vec::new(), rtt_sample);
            }
        }

        self.ack_dirty = true;

        let already_seen = (self.rx_contiguous != 0 && nz_le(s.seq, self.rx_contiguous))
            || self.rx_received_above.contains_key(&s.seq);
        if !already_seen {
            let next_cont = if self.rx_contiguous == 0 {
                1
            } else {
                next_nz_seq(self.rx_contiguous)
            };
            let seq_ahead = nz_fwd_dist(next_cont, s.seq);
            if seq_ahead >= MAX_RX_SEQ_WINDOW {
                return (Vec::new(), rtt_sample);
            }

            let want_msg = s.msg_id == self.rx_next_msg_id || nz_gt(s.msg_id, self.rx_next_msg_id);
            if want_msg {
                let msg_ahead = nz_fwd_dist(self.rx_next_msg_id, s.msg_id);
                if msg_ahead >= MAX_MSG_ID_AHEAD {
                    return (Vec::new(), rtt_sample);
                }
                if !self.rx_messages.contains_key(&s.msg_id)
                    && s.msg_id != self.rx_next_msg_id
                    && self.rx_messages.len() >= MAX_RX_PENDING_MESSAGES
                {
                    return (Vec::new(), rtt_sample);
                }
                let entry = self
                    .rx_messages
                    .entry(s.msg_id)
                    .or_insert_with(|| IncomingMessage {
                        slice_total: s.slice_total,
                        slices: BTreeMap::new(),
                    });
                if entry.slice_total != s.slice_total || s.slice_idx >= entry.slice_total {
                    return (Vec::new(), rtt_sample);
                }
                entry.slices.insert(s.slice_idx, s.data);
            }

            if self.rx_highest == 0 || nz_gt(s.seq, self.rx_highest) {
                self.rx_highest = s.seq;
            }
            if s.seq == next_cont {
                self.rx_contiguous = s.seq;
                while self
                    .rx_received_above
                    .remove(&next_nz_seq(self.rx_contiguous))
                    .is_some()
                {
                    self.rx_contiguous = next_nz_seq(self.rx_contiguous);
                }
            } else {
                self.rx_received_above.insert(s.seq, ());
            }
        }

        let mut delivered = Vec::new();
        loop {
            let ready = self
                .rx_messages
                .get(&self.rx_next_msg_id)
                .map(|m| m.slices.len() == m.slice_total as usize)
                .unwrap_or(false);
            if !ready {
                break;
            }
            let msg = self.rx_messages.remove(&self.rx_next_msg_id).unwrap();
            let total_len: usize = msg.slices.values().map(Vec::len).sum();
            let mut full = Vec::with_capacity(total_len);
            for (_, part) in msg.slices {
                full.extend_from_slice(&part);
            }
            delivered.push(full);
            self.rx_next_msg_id = next_nz_seq(self.rx_next_msg_id);
        }
        (delivered, rtt_sample)
    }

    pub fn ack_state(&self) -> (u32, u32, u64) {
        let mut bits: u64 = 0;
        if self.rx_highest != 0 {
            for offset in 1..=64u32 {
                let seq = sub_nz_seq(self.rx_highest, offset);
                let seen = (self.rx_contiguous != 0 && nz_le(seq, self.rx_contiguous))
                    || self.rx_received_above.contains_key(&seq);
                if seen {
                    bits |= 1u64 << (offset - 1);
                }
            }
        }
        (self.rx_contiguous, self.rx_highest, bits)
    }

    pub fn has_pending(&self) -> bool {
        !self.queued.is_empty() || !self.in_flight.is_empty()
    }
}

fn encode_reliable_slice(
    ch: u8,
    s: &OutgoingSlice,
    rx_cont: u32,
    rx_high: u32,
    rx_bits: u64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(RELIABLE_HDR_LEN + s.data.len());
    out.push(ch);
    out.extend_from_slice(&s.seq.to_le_bytes());
    out.extend_from_slice(&s.msg_id.to_le_bytes());
    out.extend_from_slice(&s.slice_idx.to_le_bytes());
    out.extend_from_slice(&s.slice_total.to_le_bytes());
    out.extend_from_slice(&rx_cont.to_le_bytes());
    out.extend_from_slice(&rx_high.to_le_bytes());
    out.extend_from_slice(&rx_bits.to_le_bytes());
    out.extend_from_slice(&s.data);
    out
}

pub fn decode_reliable_slice(bytes: &[u8]) -> Option<DecodedReliableSlice> {
    if bytes.len() < RELIABLE_HDR_LEN {
        return None;
    }
    Some(DecodedReliableSlice {
        channel: bytes[0],
        seq: u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]),
        msg_id: u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]),
        slice_idx: u16::from_le_bytes([bytes[9], bytes[10]]),
        slice_total: u16::from_le_bytes([bytes[11], bytes[12]]),
        rx_contiguous: u32::from_le_bytes([bytes[13], bytes[14], bytes[15], bytes[16]]),
        rx_highest: u32::from_le_bytes([bytes[17], bytes[18], bytes[19], bytes[20]]),
        rx_ack_bits: u64::from_le_bytes([
            bytes[21], bytes[22], bytes[23], bytes[24], bytes[25], bytes[26], bytes[27], bytes[28],
        ]),
        data: bytes[RELIABLE_HDR_LEN..].to_vec(),
    })
}

pub fn decode_ack_only(bytes: &[u8]) -> Option<(u8, u32, u32, u64)> {
    if bytes.len() < ACK_ONLY_LEN {
        return None;
    }
    Some((
        bytes[0],
        u32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]),
        u32::from_le_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]),
        u64::from_le_bytes([
            bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15], bytes[16],
        ]),
    ))
}

/// RFC 6298 smoothed RTT/RTTVAR tracker producing `peer_ping_ms` telemetry and adaptive ARQ RTO.
pub struct RttTracker {
    epoch: Instant,
    srtt_ms: Option<f32>,
    rttvar_ms: f32,
    next_ping_seq: u32,
    last_ping_sent: Option<Instant>,
}

impl RttTracker {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
            srtt_ms: None,
            rttvar_ms: 0.0,
            next_ping_seq: 1,
            last_ping_sent: None,
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    pub fn record_sample(&mut self, rtt_ms: u64) {
        let sample = rtt_ms.min(10_000) as f32;
        match self.srtt_ms {
            None => {
                self.srtt_ms = Some(sample);
                self.rttvar_ms = (sample * 0.5).max(10.0);
            }
            Some(prev) => {
                let err = (prev - sample).abs();
                self.rttvar_ms = 0.75 * self.rttvar_ms + 0.25 * err;
                self.srtt_ms = Some(0.875 * prev + 0.125 * sample);
            }
        }
    }

    pub fn ping_ms(&self) -> Option<u32> {
        self.srtt_ms.map(|v| v.round() as u32)
    }

    pub fn rto(&self) -> Duration {
        let ms = match self.srtt_ms {
            None => 250,
            Some(srtt) => ((srtt + 4.0 * self.rttvar_ms).ceil() as u64).clamp(25, 2500),
        };
        Duration::from_millis(ms)
    }

    pub fn maybe_build_ping(&mut self, interval: Duration) -> Option<Vec<u8>> {
        let due = match self.last_ping_sent {
            None => true,
            Some(t) => t.elapsed() >= interval,
        };
        if !due {
            return None;
        }
        self.last_ping_sent = Some(Instant::now());
        let seq = self.next_ping_seq;
        self.next_ping_seq = self.next_ping_seq.wrapping_add(1);
        let now = self.now_ms();
        let mut out = Vec::with_capacity(12);
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&now.to_le_bytes());
        Some(out)
    }
}

impl Default for RttTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reliable_channel_wraps_u32_max_to_1_and_bounds_rx_windows() {
        let mut rx = ReliableChannel::new(0);
        // Simulate state just before u32::MAX -> 1 wrap.
        rx.rx_contiguous = u32::MAX - 1;
        rx.rx_highest = u32::MAX - 1;
        rx.rx_next_msg_id = u32::MAX;

        // Out-of-order msg 1 (seq=1) arrives before msg u32::MAX (seq=u32::MAX).
        let d1 = rx.on_slice(DecodedReliableSlice {
            channel: 0,
            seq: 1,
            msg_id: 1,
            slice_idx: 0,
            slice_total: 1,
            rx_contiguous: 0,
            rx_highest: 0,
            rx_ack_bits: 0,
            data: b"after_wrap".to_vec(),
        });
        assert!(d1.is_empty());
        assert_eq!(rx.rx_highest, 1);

        // Now seq=u32::MAX arrives -> both messages deliver in exact wrapped order!
        let d2 = rx.on_slice(DecodedReliableSlice {
            channel: 0,
            seq: u32::MAX,
            msg_id: u32::MAX,
            slice_idx: 0,
            slice_total: 1,
            rx_contiguous: 0,
            rx_highest: 0,
            rx_ack_bits: 0,
            data: b"at_max".to_vec(),
        });
        assert_eq!(d2, vec![b"at_max".to_vec(), b"after_wrap".to_vec()]);
        assert_eq!(rx.rx_contiguous, 1);
        assert_eq!(rx.rx_next_msg_id, 2);

        // Duplicate seq=u32::MAX after wrap must be ignored as already seen.
        let dup = rx.on_slice(DecodedReliableSlice {
            channel: 0,
            seq: u32::MAX,
            msg_id: u32::MAX,
            slice_idx: 0,
            slice_total: 1,
            rx_contiguous: 0,
            rx_highest: 0,
            rx_ack_bits: 0,
            data: b"dup".to_vec(),
        });
        assert!(dup.is_empty());

        // Sender ACK processing across wrap clears in_flight u32::MAX & 1.
        let mut tx = ReliableChannel::new(0);
        tx.next_tx_seq = u32::MAX;
        tx.next_tx_msg_id = u32::MAX;
        tx.enqueue(b"a").unwrap();
        tx.enqueue(b"b").unwrap();
        let _ = tx.collect_outgoing(Duration::ZERO, 16);
        assert!(tx.has_pending());
        let (cont, high, bits) = rx.ack_state();
        tx.process_ack(cont, high, bits);
        assert!(!tx.has_pending());

        // Far-future seq/msg_id flood must stay bounded and never grow unbounded maps.
        for offset in 0..500u32 {
            let _ = rx.on_slice(DecodedReliableSlice {
                channel: 0,
                seq: 100_000 + offset,
                msg_id: 100_000 + offset,
                slice_idx: 0,
                slice_total: 1,
                rx_contiguous: 0,
                rx_highest: 0,
                rx_ack_bits: 0,
                data: vec![0xAA],
            });
        }
        assert!(rx.rx_received_above.len() <= MAX_RX_SEQ_WINDOW as usize);
        assert!(rx.rx_messages.len() <= MAX_RX_PENDING_MESSAGES);
    }

    #[test]
    fn rtt_tracker_wan_rto_64bit_sack_backoff_and_bounded_queue() {
        // 1. RttTracker initial RTO = 250ms, adapts cleanly above 300ms for WAN + jitter, clamped <= 2500ms.
        let mut rtt = RttTracker::new();
        assert_eq!(rtt.rto(), Duration::from_millis(250));
        rtt.record_sample(320);
        rtt.record_sample(400);
        rtt.record_sample(240);
        rtt.record_sample(380);
        let wan_rto = rtt.rto();
        assert!(
            wan_rto >= Duration::from_millis(450) && wan_rto <= Duration::from_millis(2500),
            "expected WAN RTO in 450..=2500ms, got {wan_rto:?}"
        );
        rtt.record_sample(9000);
        rtt.record_sample(9000);
        assert!(rtt.rto() <= Duration::from_millis(2500));

        // 2. 64-bit SACK acknowledges slices 2..=64 while slice 1 is missing.
        let mut tx = ReliableChannel::new(0);
        let mut rx = ReliableChannel::new(0);
        for i in 0..64u8 {
            tx.enqueue(&[i; 16]).unwrap();
        }
        let pkts = tx.collect_outgoing(Duration::from_millis(250), 64);
        assert_eq!(pkts.len(), 64);
        for raw in pkts.iter().skip(1) {
            let s = decode_reliable_slice(raw).unwrap();
            assert!(rx.on_slice(s).is_empty());
        }
        let ack_raw = rx.take_ack_only().unwrap();
        assert_eq!(ack_raw.len(), ACK_ONLY_LEN);
        let (_, cont, high, bits) = decode_ack_only(&ack_raw).unwrap();
        assert_eq!(cont, 0);
        assert_eq!(high, 64);
        tx.process_ack(cont, high, bits);
        assert_eq!(tx.in_flight.len(), 1, "all 63 received slices must be SACKed by 64-bit mask");
        assert!(tx.in_flight.contains_key(&1));

        // 3. Per-slice exponential backoff suppresses premature retries.
        let slice1 = tx.in_flight.get_mut(&1).unwrap();
        slice1.last_sent = Some(Instant::now() - Duration::from_millis(300));
        let r1 = tx.collect_outgoing(Duration::from_millis(250), 64);
        assert_eq!(r1.len(), 1, "first retry due at 1x RTO (250ms)");
        assert_eq!(tx.in_flight[&1].retransmits, 1);
        // Backdating by 300ms again must NOT trigger second retry because backoff is now 2x RTO (500ms)!
        tx.in_flight.get_mut(&1).unwrap().last_sent =
            Some(Instant::now() - Duration::from_millis(300));
        let r2 = tx.collect_outgoing(Duration::from_millis(250), 64);
        assert!(r2.is_empty(), "second retry must wait for 2x RTO exponential backoff");

        // 4. Bounded queued cap rejects overflow atomically without unbounded growth.
        let mut capped = ReliableChannel::new(1);
        let big = vec![0x5Au8; 64 * 1024];
        let mut ok_count = 0usize;
        let mut hit_err = false;
        for _ in 0..256 {
            match capped.enqueue(&big) {
                Ok(()) => ok_count += 1,
                Err(_) => {
                    hit_err = true;
                    break;
                }
            }
        }
        assert!(hit_err, "ReliableChannel::enqueue must bound queued bytes at MAX_QUEUED_BYTES");
        assert!(ok_count >= 100);
        assert!(capped.queued_bytes() <= MAX_QUEUED_BYTES);
        assert!(capped.queued_slices() <= MAX_QUEUED_SLICES);
    }
}
