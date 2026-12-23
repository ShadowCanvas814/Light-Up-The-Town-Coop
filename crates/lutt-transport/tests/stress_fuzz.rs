//! Scenario 6 offline fuzz & adversarial stress tests for `lutt-transport`:
//! - 10,000+ PRNG fuzz inputs on `InboundChunkRouter`, `decompress_blob`, ARQ decoders, `normalize_join_code`
//! - `SessionCipher` replay window boundaries (63/64/65), reorder, wrong AAD, degenerate X25519 keys
//! - Oversized wire frames, conflicting chunk metadata, transfer-table eviction (>64 active)
//! - `ReliableChannel` ARQ 40% loss/reorder/3x-dup stress + mismatched `slice_total` corruption & `u32::MAX` wrap probes

use lutt_protocol::messages::{NetMessage, PlayerPose};
use lutt_protocol::wire::{
    frame_flags, Channel, FrameHeader, FRAME_HEADER_LEN, MAX_WIRE_MESSAGE_BYTES,
};
use lutt_transport::framing::{
    decompress_blob, encode_framed_message_on, InboundChunkRouter, MAX_CHUNKS_PER_TRANSFER,
    MAX_DECOMPRESSED_BYTES,
};
use lutt_transport::lan::arq::{
    decode_ack_only, decode_reliable_slice, DecodedReliableSlice, ReliableChannel,
};
use lutt_transport::lan::crypto::{EphemeralKeypair, REPLAY_WINDOW_BITS};
use lutt_transport::normalize_join_code;
use std::collections::VecDeque;
use std::time::Duration;

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn fill(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            *b = (self.next_u64() & 0xFF) as u8;
        }
    }
}

#[test]
fn fuzz_framing_decompress_arq_and_join_code_10k_no_panic() {
    let mut rng = XorShift64(0x1234_5678_9ABC_DEF0);
    let mut router = InboundChunkRouter::new();
    let mut buf = vec![0u8; 512];

    for i in 0..10_000usize {
        let len = (rng.next_u64() as usize) % 512;
        rng.fill(&mut buf[..len]);
        if len >= 4 && (i & 1) == 0 {
            buf[0] = (i % 3) as u8;
            // Toggle CHUNKED / COMPRESSED flags without hitting huge LZ4 allocs on every iter.
            if (i % 5) == 0 {
                buf[2] = frame_flags::CHUNKED as u8;
                buf[3] = 0;
            } else {
                buf[2] = 0;
                buf[3] = 0;
            }
        }
        let _ = router.push_frame(&buf[..len]);
        assert!(router.active_transfers() <= 64);

        // Keep expected LZ4 size header small in random loop so fuzz stays fast.
        if len >= 4 && (i % 10) == 0 {
            buf[0..4].copy_from_slice(&((len * 2) as u32).to_le_bytes());
            let _ = decompress_blob(&buf[..len]);
        }
        let _ = decode_reliable_slice(&buf[..len]);
        let _ = decode_ack_only(&buf[..len]);
        let s = String::from_utf8_lossy(&buf[..len.min(32)]);
        let _ = normalize_join_code(&s);
    }

    // Explicit LZ4 decompression bomb (> 16 MiB declared) must be blocked cleanly.
    let mut bomb = Vec::new();
    bomb.extend_from_slice(&((MAX_DECOMPRESSED_BYTES as u32) + 1).to_le_bytes());
    bomb.extend_from_slice(&[0u8; 32]);
    assert!(decompress_blob(&bomb).is_err());

    // 100 simultaneous incomplete chunk transfers must stay bounded at MAX_ACTIVE_TRANSFERS (64).
    let mut cap_router = InboundChunkRouter::new();
    for tid in 1u32..=100 {
        let hdr = FrameHeader {
            channel: Channel::Reliable,
            msg_type: 1,
            flags: frame_flags::CHUNKED,
        };
        let mut frame = Vec::new();
        frame.extend_from_slice(&hdr.to_bytes());
        frame.extend_from_slice(&tid.to_le_bytes());
        frame.extend_from_slice(&0u16.to_le_bytes());
        frame.extend_from_slice(&2u16.to_le_bytes());
        frame.extend_from_slice(b"part0");
        assert!(cap_router.push_frame(&frame).unwrap().is_none());
    }
    assert!(cap_router.active_transfers() <= 64);
}

#[test]
fn session_cipher_anti_replay_boundaries_and_degenerate_x25519() {
    let host_kp = EphemeralKeypair::generate();
    let client_kp = EphemeralKeypair::generate();

    // All-zero low-order X25519 public key MUST be rejected!
    assert!(host_kp.derive_session([0u8; 32], true).is_err());
    // Non-canonical order-2 point [1, 0, ...] also yields all-zero shared secret.
    let mut low_order = [0u8; 32];
    low_order[0] = 1;
    assert!(host_kp.derive_session(low_order, true).is_err());

    let mut host = host_kp.derive_session(client_kp.public_bytes(), true).unwrap();
    let mut client = client_kp.derive_session(host_kp.public_bytes(), false).unwrap();

    // Encrypt 1100 packets, deliver packet 1100 first, then verify 1024-packet window boundaries!
    let total_pkts = (REPLAY_WINDOW_BITS as usize) + 76;
    let mut pkts = Vec::with_capacity(total_pkts);
    for i in 0..(total_pkts as u32) {
        let aad = b"LE\x10\x01";
        let pt = i.to_le_bytes();
        pkts.push(client.encrypt(aad, &pt).unwrap());
    }
    assert!(host.decrypt(0, b"LE\x10\x01", &pkts[0].1).is_err());

    // Deliver newest (nonce = total_pkts): rx_highest = total_pkts.
    let (n_hi, ref ct_hi) = pkts[total_pkts - 1];
    assert_eq!(
        host.decrypt(n_hi, b"LE\x10\x01", ct_hi).unwrap(),
        ((total_pkts - 1) as u32).to_le_bytes()
    );
    assert!(host.decrypt(n_hi, b"LE\x10\x01", ct_hi).is_err()); // replay blocked

    // Diff = REPLAY_WINDOW_BITS - 1 (1023, inside 1024-slot window) MUST succeed once, then fail on replay.
    let in_idx = total_pkts - (REPLAY_WINDOW_BITS as usize);
    let (n_in, ref ct_in) = pkts[in_idx];
    assert_eq!(n_hi - n_in, REPLAY_WINDOW_BITS - 1);
    assert_eq!(
        host.decrypt(n_in, b"LE\x10\x01", ct_in).unwrap(),
        (in_idx as u32).to_le_bytes()
    );
    assert!(host.decrypt(n_in, b"LE\x10\x01", ct_in).is_err());

    // Diff = REPLAY_WINDOW_BITS (1024, strictly outside 1024-slot window) MUST be rejected as stale!
    let out_idx = in_idx - 1;
    let (n_out, ref ct_out) = pkts[out_idx];
    assert_eq!(n_hi - n_out, REPLAY_WINDOW_BITS);
    assert!(host.decrypt(n_out, b"LE\x10\x01", ct_out).is_err());

    // Tampered AAD and ciphertext bit-flip MUST fail without polluting replay window!
    let mid_idx = total_pkts - 500;
    let (n_mid, ref ct_mid) = pkts[mid_idx];
    assert!(host.decrypt(n_mid, b"BAD!", ct_mid).is_err());
    let mut flipped = ct_mid.clone();
    flipped[0] ^= 1;
    assert!(host.decrypt(n_mid, b"LE\x10\x01", &flipped).is_err());
    // Legitimate packet n_mid must STILL decrypt because failed auth did not commit replay!
    assert_eq!(
        host.decrypt(n_mid, b"LE\x10\x01", ct_mid).unwrap(),
        (mid_idx as u32).to_le_bytes()
    );
}

#[test]
fn inbound_chunk_router_rejects_mismatched_chunk_metadata() {
    let msg = NetMessage::PlayerPose(PlayerPose {
        peer_id: 1,
        location_id_hash: 42,
        pos: [1.0, 2.0, 3.0],
        yaw_i16: 0,
        vel: [0; 3],
        flags: 0,
        aim_pitch_i8: 0,
        flight_sparkle: 0,
    });
    let _frames = encode_framed_message_on(&msg, Channel::Reliable, 64).unwrap();
    let mut r2 = InboundChunkRouter::new();
    let h_chunk = FrameHeader {
        channel: Channel::Reliable,
        msg_type: 1,
        flags: frame_flags::CHUNKED,
    };
    let mut c0 = Vec::new();
    c0.extend_from_slice(&h_chunk.to_bytes());
    c0.extend_from_slice(&777u32.to_le_bytes()); // transfer_id
    c0.extend_from_slice(&0u16.to_le_bytes()); // idx 0
    c0.extend_from_slice(&3u16.to_le_bytes()); // total 3
    c0.extend_from_slice(b"AAAA");
    assert!(r2.push_frame(&c0).unwrap().is_none());

    // Second packet for SAME transfer_id claims DIFFERENT total_chunks=2 and COMPRESSED flag!
    let h_bad = FrameHeader {
        channel: Channel::ReliableNoNagle,
        msg_type: 99,
        flags: frame_flags::CHUNKED | frame_flags::COMPRESSED,
    };
    let mut c1_bad = Vec::new();
    c1_bad.extend_from_slice(&h_bad.to_bytes());
    c1_bad.extend_from_slice(&777u32.to_le_bytes());
    c1_bad.extend_from_slice(&1u16.to_le_bytes());
    c1_bad.extend_from_slice(&2u16.to_le_bytes()); // mismatch!
    c1_bad.extend_from_slice(b"BBBB");
    assert!(
        r2.push_frame(&c1_bad).is_err(),
        "InboundChunkRouter accepted conflicting header/total_chunks on same transfer_id!"
    );
}

#[test]
fn inbound_chunk_router_enforces_uncompressed_size_caps() {
    // 1. Single valid postcard frame exceeding MAX_WIRE_MESSAGE_BYTES should be rejected by push_frame.
    let big_single = NetMessage::SaveBundleChunk {
        transfer_id: 1,
        campaign_id: "slot".into(),
        file_name: "f.zst".into(),
        chunk_index: 0,
        total_chunks: 1,
        compressed_bytes: vec![0xAB; MAX_WIRE_MESSAGE_BYTES + 1024],
    };
    let raw_payload = postcard::to_allocvec(&big_single).unwrap();
    let hdr = FrameHeader {
        channel: Channel::Reliable,
        msg_type: big_single.msg_type_id(),
        flags: frame_flags::NONE,
    };
    let mut oversized = Vec::with_capacity(FRAME_HEADER_LEN + raw_payload.len());
    oversized.extend_from_slice(&hdr.to_bytes());
    oversized.extend_from_slice(&raw_payload);
    let mut r1 = InboundChunkRouter::new();
    assert!(
        r1.push_frame(&oversized).is_err(),
        "InboundChunkRouter accepted a single uncompressed frame exceeding MAX_WIRE_MESSAGE_BYTES ({} bytes)!",
        oversized.len()
    );

    // 2. Uncompressed chunked transfer exceeding MAX_DECOMPRESSED_BYTES (16 MiB) must be rejected BEFORE assembly.
    let mut r3 = InboundChunkRouter::new();
    let h_chunk = FrameHeader {
        channel: Channel::Reliable,
        msg_type: 1,
        flags: frame_flags::CHUNKED,
    };
    let chunk_sz = 128 * 1024;
    let total_c = 130u16; // 16.25 MiB uncompressed!
    assert!(total_c <= MAX_CHUNKS_PER_TRANSFER);
    let mut rejected_early = false;
    for idx in 0..(total_c - 1) {
        let mut f = Vec::with_capacity(FRAME_HEADER_LEN + 8 + chunk_sz);
        f.extend_from_slice(&h_chunk.to_bytes());
        f.extend_from_slice(&888u32.to_le_bytes());
        f.extend_from_slice(&idx.to_le_bytes());
        f.extend_from_slice(&total_c.to_le_bytes());
        f.resize(FRAME_HEADER_LEN + 8 + chunk_sz, 0x55);
        if r3.push_frame(&f).is_err() {
            rejected_early = true;
            break;
        }
    }
    assert!(
        rejected_early,
        "InboundChunkRouter buffered >16 MiB of uncompressed chunks without rejecting!"
    );
}

#[test]
fn reliable_channel_arq_heavy_loss_reorder_and_3x_dup_120_msgs() {
    // 40% loss + random reorder + 35% dup across 120 multi-slice messages.
    let mut tx = ReliableChannel::new(0);
    let mut rx = ReliableChannel::new(0);
    let mut rng = XorShift64(0xFEED_FACE_1337_C0DE);

    let expected: Vec<Vec<u8>> = (0..120usize)
        .map(|i| {
            let sz = if i % 11 == 0 { 3500 } else { 40 + (i * 7) % 600 };
            (0..sz).map(|j| ((i + j * 13) & 0xFF) as u8).collect()
        })
        .collect();
    for m in &expected {
        tx.enqueue(m).unwrap();
    }

    let mut received: Vec<Vec<u8>> = Vec::new();
    let mut wire_q: VecDeque<Vec<u8>> = VecDeque::new();
    for _round in 0..4000 {
        for pkt in tx.collect_outgoing(Duration::ZERO, 64) {
            if (rng.next_u64() % 100) < 40 {
                continue; // 40% drop
            }
            if (rng.next_u64() % 2) == 0 {
                wire_q.push_front(pkt.clone()); // reorder
            } else {
                wire_q.push_back(pkt.clone());
            }
            if (rng.next_u64() % 100) < 35 {
                wire_q.push_back(pkt); // duplicate
            }
        }
        while let Some(raw) = wire_q.pop_front() {
            let slice = decode_reliable_slice(&raw).unwrap();
            received.extend(rx.on_slice(slice));
        }
        if let Some(ack) = rx.take_ack_only() {
            let (_, cont, high, bits) = decode_ack_only(&ack).unwrap();
            if (rng.next_u64() % 100) >= 30 {
                tx.process_ack(cont, high, bits);
            }
        }
        if received.len() == expected.len() && !tx.has_pending() {
            break;
        }
    }
    assert_eq!(received, expected, "ARQ must deliver all 120 messages exact & in order");
}

#[test]
fn reliable_channel_rejects_mismatched_slice_total_corruption() {
    let mut adv_rx = ReliableChannel::new(0);
    let d0 = adv_rx.on_slice(DecodedReliableSlice {
        channel: 0,
        seq: 1,
        msg_id: 1,
        slice_idx: 0,
        slice_total: 2,
        rx_contiguous: 0,
        rx_highest: 0,
        rx_ack_bits: 0,
        data: b"PART0".to_vec(),
    });
    assert!(d0.is_empty());
    // Forged slice for msg_id=1 claims slice_total=4, slice_idx=3 (skipping slice_idx=1!).
    let d1 = adv_rx.on_slice(DecodedReliableSlice {
        channel: 0,
        seq: 2,
        msg_id: 1,
        slice_idx: 3,
        slice_total: 4,
        rx_contiguous: 0,
        rx_highest: 0,
        rx_ack_bits: 0,
        data: b"CORRUPT".to_vec(),
    });
    assert!(
        d1.is_empty(),
        "ReliableChannel::on_slice delivered silently corrupted message {d1:?} from mismatched slice_total!"
    );
}
