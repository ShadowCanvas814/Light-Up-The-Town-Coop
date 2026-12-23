//! Host -> Guest zstd-compressed save-bundle codec (`CH_BOOTSTRAP`) & chunking helpers.
//!
//! - `pack_bootstrap_bundle(campaign_id)` reads `Coop/<campaign_id>/*.sav`, strips Host's
//!   `UserOptions` from `user_0.sav` via `lutt_gvas`, checksums every file, and compresses
//!   the bundle with zstd.
//! - `unpack_bootstrap_bundle(host_steam_id, campaign_id, zstd_bytes)` enforces decompression
//!   bomb limits, validates every filename against traversal, validates GVAS headers, grafts
//!   local Guest `UserOptions`, writes files atomically into
//!   `SaveGames/Coop/_guest_cache/<host_steam_id>_<campaign_id>/`, and activates the guest cache.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use lutt_gvas::decode;
use lutt_protocol::messages::NetMessage;

use crate::sync::gvas_options::{graft_user_options_bytes, strip_user_options_from_bytes};
use crate::sync::save_isolation::{
    atomic_write_bytes, coop_campaign_dir, guest_cache_dir_and_prefix, record_bundle_packed,
    record_bundle_unpacked, resolve_save_games_dir, set_active_guest_cache,
    validate_bundle_file_name, validate_campaign_id, SaveIsolationError,
};

pub const BOOTSTRAP_MAGIC: [u8; 8] = *b"LUTTSAV1";
pub const BOOTSTRAP_SCHEMA_VERSION: u16 = 1;
pub const MAX_BOOTSTRAP_UNCOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_BOOTSTRAP_COMPRESSED_BYTES: usize = MAX_BOOTSTRAP_UNCOMPRESSED_BYTES;
pub const MAX_BOOTSTRAP_CHUNKS: u16 = 512;
pub const MAX_BUNDLE_FILES: usize = 64;
pub const MAX_BUNDLE_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_ZSTD_LEVEL: i32 = 3;
pub const DEFAULT_BOOTSTRAP_CHUNK_BYTES: usize = 48 * 1024;

/// Metadata returned when Guest atomically unpacks and activates a Host bootstrap bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestCacheInfo {
    pub host_steam_id: u64,
    pub campaign_id: String,
    pub cache_dir: PathBuf,
    pub rel_prefix: String,
    pub files_written: Vec<String>,
    pub user_options_grafted: bool,
}

#[derive(Debug, Clone)]
struct BundleEntry {
    file_name: String,
    bytes: Vec<u8>,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn encode_bundle_envelope(campaign_id: &str, entries: &[BundleEntry]) -> Result<Vec<u8>, SaveIsolationError> {
    if entries.len() > MAX_BUNDLE_FILES {
        return Err(SaveIsolationError::Bundle(format!(
            "too many files in bundle: {} > {}",
            entries.len(),
            MAX_BUNDLE_FILES
        )));
    }
    let cid_bytes = campaign_id.as_bytes();
    let cid_len = u16::try_from(cid_bytes.len())
        .map_err(|_| SaveIsolationError::Bundle("campaign_id exceeds u16 length".to_string()))?;

    let mut out = Vec::with_capacity(4096);
    out.extend_from_slice(&BOOTSTRAP_MAGIC);
    out.extend_from_slice(&BOOTSTRAP_SCHEMA_VERSION.to_le_bytes());
    out.extend_from_slice(&cid_len.to_le_bytes());
    out.extend_from_slice(cid_bytes);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());

    for entry in entries {
        let name_bytes = entry.file_name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| SaveIsolationError::Bundle("file name exceeds u16 length".to_string()))?;
        let data_len = u32::try_from(entry.bytes.len())
            .map_err(|_| SaveIsolationError::Bundle("file exceeds u32 length".to_string()))?;
        let checksum = fnv1a_64(&entry.bytes);
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&entry.bytes);
        out.extend_from_slice(&checksum.to_le_bytes());
    }
    Ok(out)
}

fn decode_bundle_envelope(raw: &[u8]) -> Result<(String, Vec<BundleEntry>), SaveIsolationError> {
    let mut pos = 0usize;
    let take = |pos: &mut usize, n: usize| -> Result<&[u8], SaveIsolationError> {
        let end = pos
            .checked_add(n)
            .ok_or_else(|| SaveIsolationError::Bundle("bundle offset overflow".to_string()))?;
        if end > raw.len() {
            return Err(SaveIsolationError::Bundle(format!(
                "truncated bundle needing {n} bytes at offset {}",
                *pos
            )));
        }
        let s = &raw[*pos..end];
        *pos = end;
        Ok(s)
    };

    let magic = take(&mut pos, 8)?;
    if magic != BOOTSTRAP_MAGIC {
        return Err(SaveIsolationError::Bundle("invalid bootstrap bundle magic".to_string()));
    }
    let version = u16::from_le_bytes(take(&mut pos, 2)?.try_into().unwrap());
    if version != BOOTSTRAP_SCHEMA_VERSION {
        return Err(SaveIsolationError::Bundle(format!(
            "unsupported bootstrap bundle schema version {version}"
        )));
    }
    let cid_len = u16::from_le_bytes(take(&mut pos, 2)?.try_into().unwrap()) as usize;
    let cid_str = std::str::from_utf8(take(&mut pos, cid_len)?)
        .map_err(|_| SaveIsolationError::Bundle("non-UTF-8 campaign_id in bundle".to_string()))?;
    let embedded_cid = validate_campaign_id(cid_str)?;

    let file_count = u16::from_le_bytes(take(&mut pos, 2)?.try_into().unwrap()) as usize;
    if file_count > MAX_BUNDLE_FILES {
        return Err(SaveIsolationError::Bundle(format!(
            "invalid bundle file count {file_count}"
        )));
    }

    let mut entries = Vec::with_capacity(file_count);
    let mut seen_lower = HashSet::with_capacity(file_count);
    for _ in 0..file_count {
        let name_len = u16::from_le_bytes(take(&mut pos, 2)?.try_into().unwrap()) as usize;
        let name_raw = std::str::from_utf8(take(&mut pos, name_len)?)
            .map_err(|_| SaveIsolationError::Bundle("non-UTF-8 file name in bundle".to_string()))?;
        let file_name = validate_bundle_file_name(name_raw)?;
        let lower = file_name.to_ascii_lowercase();
        if !seen_lower.insert(lower) {
            return Err(SaveIsolationError::Bundle(format!(
                "duplicate file in bundle: {file_name}"
            )));
        }
        let data_len = u32::from_le_bytes(take(&mut pos, 4)?.try_into().unwrap()) as usize;
        if data_len == 0 || data_len > MAX_BUNDLE_FILE_BYTES {
            return Err(SaveIsolationError::Bundle(format!(
                "invalid file size {data_len} for {file_name}"
            )));
        }
        let bytes = take(&mut pos, data_len)?.to_vec();
        let expected_hash = u64::from_le_bytes(take(&mut pos, 8)?.try_into().unwrap());
        let actual_hash = fnv1a_64(&bytes);
        if actual_hash != expected_hash {
            return Err(SaveIsolationError::Bundle(format!(
                "checksum mismatch for {file_name}"
            )));
        }
        entries.push(BundleEntry { file_name, bytes });
    }
    if pos != raw.len() {
        return Err(SaveIsolationError::Bundle(format!(
            "trailing {} unexpected bytes in bundle",
            raw.len() - pos
        )));
    }
    Ok((embedded_cid, entries))
}

/// Pack a Host co-op campaign (`<save_games_dir>/Coop/<campaign_id>/*.sav`) into a
/// zstd-compressed `CH_BOOTSTRAP` bundle, stripping Host's `UserOptions` from `user_0.sav`.
pub fn pack_bootstrap_bundle_in(
    save_games_dir: &Path,
    campaign_id: &str,
) -> Result<Vec<u8>, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    let dir = coop_campaign_dir(save_games_dir, &id)?;
    if !dir.is_dir() {
        return Err(SaveIsolationError::SlotNotFound(id));
    }

    let mut sav_paths = Vec::new();
    let rd = fs::read_dir(&dir)
        .map_err(|e| SaveIsolationError::Io(format!("read_dir {}: {e}", dir.display())))?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() {
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                if name.to_ascii_lowercase().ends_with(".sav") {
                    sav_paths.push((validate_bundle_file_name(name)?, p));
                }
            }
        }
    }
    // Deterministic ordering: MasterSaveData.sav -> user_0.sav -> level saves alphabetically.
    // Note: brand-new co-op slots have 0 `.sav` files before the Host's first save; packing a
    // valid 0-file envelope lets Guests transition out of `_pending` isolation immediately
    // without stalling `guest_bootstrap_pending`.
    sav_paths.sort_by(|(a, _), (b, _)| {
        let rank = |s: &str| {
            if s.eq_ignore_ascii_case("MasterSaveData.sav") {
                0
            } else if s.eq_ignore_ascii_case("user_0.sav") {
                1
            } else {
                2
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
    });

    let mut entries = Vec::with_capacity(sav_paths.len());
    for (file_name, path) in sav_paths {
        let raw = fs::read(&path)
            .map_err(|e| SaveIsolationError::Io(format!("read {}: {e}", path.display())))?;
        let final_bytes = if file_name.eq_ignore_ascii_case("user_0.sav") {
            let (stripped, _) = strip_user_options_from_bytes(&raw)?;
            stripped
        } else {
            decode(&raw).map_err(|e| {
                SaveIsolationError::Gvas(format!("validate GVAS {file_name} before pack: {e}"))
            })?;
            raw
        };
        entries.push(BundleEntry {
            file_name,
            bytes: final_bytes,
        });
    }

    let envelope = encode_bundle_envelope(&id, &entries)?;
    let compressed = zstd::stream::encode_all(envelope.as_slice(), DEFAULT_ZSTD_LEVEL)
        .map_err(|e| SaveIsolationError::Compression(format!("zstd compress bundle: {e}")))?;
    record_bundle_packed();
    Ok(compressed)
}

/// Decompress, validate, graft Guest `UserOptions`, and atomically unpack a Host bootstrap
/// bundle into `<save_games_dir>/Coop/_guest_cache/<host_steam_id>_<campaign_id>/`.
pub fn unpack_bootstrap_bundle_in(
    save_games_dir: &Path,
    host_steam_id: u64,
    campaign_id: &str,
    zstd_bytes: &[u8],
    activate_global: bool,
) -> Result<GuestCacheInfo, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    if zstd_bytes.len() > MAX_BOOTSTRAP_COMPRESSED_BYTES {
        return Err(SaveIsolationError::Bundle(format!(
            "compressed bundle exceeds {MAX_BOOTSTRAP_COMPRESSED_BYTES} byte limit"
        )));
    }

    // Bomb-protected streaming zstd decompression.
    let decoder = zstd::stream::read::Decoder::new(zstd_bytes)
        .map_err(|e| SaveIsolationError::Compression(format!("zstd decoder init: {e}")))?;
    let mut limited = decoder.take((MAX_BOOTSTRAP_UNCOMPRESSED_BYTES + 1) as u64);
    let mut uncompressed = Vec::new();
    limited
        .read_to_end(&mut uncompressed)
        .map_err(|e| SaveIsolationError::Compression(format!("zstd decompress bundle: {e}")))?;
    if uncompressed.len() > MAX_BOOTSTRAP_UNCOMPRESSED_BYTES {
        return Err(SaveIsolationError::Bundle(format!(
            "uncompressed bundle exceeds {MAX_BOOTSTRAP_UNCOMPRESSED_BYTES} byte limit"
        )));
    }

    let (embedded_cid, mut entries) = decode_bundle_envelope(&uncompressed)?;
    if !embedded_cid.eq_ignore_ascii_case(&id) {
        return Err(SaveIsolationError::Bundle(format!(
            "bundle campaign_id mismatch: envelope={embedded_cid:?} expected={id:?}"
        )));
    }

    // Validate all GVAS payloads in memory BEFORE touching disk.
    let solo_user_path = save_games_dir.join("user_0.sav");
    let solo_user_bytes = if solo_user_path.is_file() {
        Some(fs::read(&solo_user_path).map_err(|e| {
            SaveIsolationError::Io(format!("read solo {}: {e}", solo_user_path.display()))
        })?)
    } else {
        None
    };

    let mut user_options_grafted = false;
    for entry in &mut entries {
        if entry.file_name.eq_ignore_ascii_case("user_0.sav") {
            let (stripped, _) = strip_user_options_from_bytes(&entry.bytes)?;
            entry.bytes = if let Some(ref solo_bytes) = solo_user_bytes {
                let (merged, grafted) = graft_user_options_bytes(solo_bytes, &stripped)?;
                user_options_grafted = grafted;
                merged
            } else {
                stripped
            };
        } else {
            decode(&entry.bytes).map_err(|e| {
                SaveIsolationError::Gvas(format!(
                    "validate incoming GVAS {}: {e}",
                    entry.file_name
                ))
            })?;
        }
    }

    let (cache_dir, rel_prefix) = guest_cache_dir_and_prefix(save_games_dir, host_steam_id, &id)?;
    fs::create_dir_all(&cache_dir)
        .map_err(|e| SaveIsolationError::Io(format!("create {}: {e}", cache_dir.display())))?;

    let mut written_lower = HashSet::with_capacity(entries.len());
    let mut files_written = Vec::with_capacity(entries.len());
    for entry in &entries {
        let dst = cache_dir.join(&entry.file_name);
        atomic_write_bytes(&dst, &entry.bytes)?;
        written_lower.insert(entry.file_name.to_ascii_lowercase());
        files_written.push(entry.file_name.clone());
    }

    // Remove stale .sav files from an older session for the same (host_steam_id, campaign_id).
    if let Ok(rd) = fs::read_dir(&cache_dir) {
        for item in rd.flatten() {
            let p = item.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with(".sav") && !written_lower.contains(&lower) {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }
    }

    if activate_global {
        set_active_guest_cache(host_steam_id, &id, &rel_prefix);
    }
    record_bundle_unpacked();

    Ok(GuestCacheInfo {
        host_steam_id,
        campaign_id: id,
        cache_dir,
        rel_prefix,
        files_written,
        user_options_grafted,
    })
}

/// Host save-bundle packer using the resolved SaveGames directory.
pub fn pack_bootstrap_bundle(campaign_id: &str) -> Result<Vec<u8>, SaveIsolationError> {
    pack_bootstrap_bundle_in(&resolve_save_games_dir(), campaign_id)
}

/// Guest save-bundle unpacker using the resolved SaveGames directory;
/// validates names, grafts Guest `UserOptions`, writes atomically, and activates guest cache.
pub fn unpack_bootstrap_bundle(
    host_steam_id: u64,
    campaign_id: &str,
    zstd_bytes: &[u8],
) -> Result<GuestCacheInfo, SaveIsolationError> {
    unpack_bootstrap_bundle_in(&resolve_save_games_dir(), host_steam_id, campaign_id, zstd_bytes, true)
}

/// Split a compressed bootstrap bundle into `lutt_protocol::NetMessage::SaveBundleChunk` frames
/// ready for reliable `CH_BOOTSTRAP` (Channel 1) delivery.
pub fn split_bundle_into_net_chunks(
    transfer_id: u32,
    campaign_id: &str,
    zstd_bytes: &[u8],
    chunk_size: usize,
) -> Result<Vec<NetMessage>, SaveIsolationError> {
    let id = validate_campaign_id(campaign_id)?;
    let step = chunk_size.max(1024);
    let total_usize = zstd_bytes.len().div_ceil(step).max(1);
    let total_chunks = u16::try_from(total_usize)
        .map_err(|_| SaveIsolationError::Bundle("bundle requires > u16::MAX chunks".to_string()))?;
    if total_chunks > MAX_BOOTSTRAP_CHUNKS {
        return Err(SaveIsolationError::Bundle(format!(
            "bundle requires {total_chunks} chunks (> {MAX_BOOTSTRAP_CHUNKS})"
        )));
    }

    let mut msgs = Vec::with_capacity(total_usize);
    for (idx, chunk) in zstd_bytes.chunks(step).enumerate() {
        msgs.push(NetMessage::SaveBundleChunk {
            transfer_id,
            campaign_id: id.clone(),
            file_name: "bootstrap.zst".to_string(),
            chunk_index: idx as u16,
            total_chunks,
            compressed_bytes: chunk.to_vec(),
        });
    }
    Ok(msgs)
}

/// Stateful reassembler for incoming `NetMessage::SaveBundleChunk` packets on Guest.
#[derive(Debug, Default)]
pub struct BootstrapChunkAssembler {
    transfer_id: Option<u32>,
    campaign_id: String,
    total_chunks: u16,
    accumulated_bytes: usize,
    chunks: BTreeMap<u16, Vec<u8>>,
}

impl BootstrapChunkAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push one `SaveBundleChunk`. Returns `Ok(Some((campaign_id, full_zstd_bytes)))` once complete.
    pub fn push_chunk(
        &mut self,
        transfer_id: u32,
        campaign_id: &str,
        chunk_index: u16,
        total_chunks: u16,
        compressed_bytes: Vec<u8>,
    ) -> Result<Option<(String, Vec<u8>)>, SaveIsolationError> {
        let id = validate_campaign_id(campaign_id)?;
        if total_chunks == 0 || total_chunks > MAX_BOOTSTRAP_CHUNKS || chunk_index >= total_chunks {
            return Err(SaveIsolationError::Bundle(format!(
                "invalid chunk index {chunk_index}/{total_chunks} (max chunks {MAX_BOOTSTRAP_CHUNKS})"
            )));
        }
        if compressed_bytes.len() > MAX_BOOTSTRAP_COMPRESSED_BYTES {
            return Err(SaveIsolationError::Bundle(format!(
                "chunk payload {} exceeds {MAX_BOOTSTRAP_COMPRESSED_BYTES} byte cap",
                compressed_bytes.len()
            )));
        }
        if self.transfer_id != Some(transfer_id) {
            self.transfer_id = Some(transfer_id);
            self.campaign_id = id;
            self.total_chunks = total_chunks;
            self.accumulated_bytes = 0;
            self.chunks.clear();
        } else if self.total_chunks != total_chunks || self.campaign_id != id {
            return Err(SaveIsolationError::Bundle(
                "inconsistent SaveBundleChunk metadata within transfer".to_string(),
            ));
        }

        let prev_len = self.chunks.get(&chunk_index).map(Vec::len).unwrap_or(0);
        let next_total = self
            .accumulated_bytes
            .saturating_sub(prev_len)
            .checked_add(compressed_bytes.len())
            .ok_or_else(|| {
                SaveIsolationError::Bundle("bootstrap compressed byte counter overflow".to_string())
            })?;
        if next_total > MAX_BOOTSTRAP_COMPRESSED_BYTES {
            return Err(SaveIsolationError::Bundle(format!(
                "accumulated bootstrap transfer exceeds {MAX_BOOTSTRAP_COMPRESSED_BYTES} byte cap"
            )));
        }
        self.accumulated_bytes = next_total;
        self.chunks.insert(chunk_index, compressed_bytes);
        if self.chunks.len() == self.total_chunks as usize {
            let mut full = Vec::with_capacity(self.accumulated_bytes);
            for i in 0..self.total_chunks {
                if let Some(part) = self.chunks.remove(&i) {
                    full.extend_from_slice(&part);
                }
            }
            let done_cid = std::mem::take(&mut self.campaign_id);
            self.transfer_id = None;
            self.total_chunks = 0;
            self.accumulated_bytes = 0;
            return Ok(Some((done_cid, full)));
        }
        Ok(None)
    }
}
