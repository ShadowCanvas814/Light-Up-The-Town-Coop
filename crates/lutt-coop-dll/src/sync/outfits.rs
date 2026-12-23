//! 3-slot outfit and custom RGB color sync (`Body`, `Neck`, `Head`).
//!
//! Supports all 34 verified `CL_*` and `CI_*` clothing items across Body/Neck/Head
//! and isolates remote proxy `CustomClothingManager` writes so local wardrobe edits
//! never clobber remote peers.

use core::ffi::c_void;
use core::mem::size_of;
use std::collections::{BTreeMap, HashMap};

use lutt_protocol::messages::{NetMessage, OutfitSlot};
use lutt_protocol::{is_valid_clothing_asset_path, PeerId};
use lutt_ue5::{
    find_property, global_name_pool, is_readable_range, resolve_property_offset, slate_visibility,
    static_find_object, static_load_object, with_mod_call_guard, EngineGlobals, FLinearColor,
    FMemory, FName, FProperty, TArray, UFunction, UObject, UScriptStruct, UeFString,
};
use serde::Serialize;

use crate::logger;
use crate::ui::registry::ue_ui;

pub const SECTION_BODY: u8 = 0;
pub const SECTION_NECK: u8 = 1;
pub const SECTION_HEAD: u8 = 2;

pub const PATH_COLOR_PALETTE_DEFAULT: &str =
    "/Game/Blueprints/Clothing/ColorPalette_Default.ColorPalette_Default";
pub const PATH_GLOBAL_CLOTHING_MANAGER_CLASS: &str =
    "/Game/Blueprints/Clothing/BP_GlobalClothingManager.BP_GlobalClothingManager_C";
pub const PATH_CUSTOM_CLOTHING_MANAGER_CLASS: &str =
    "/Game/Blueprints/Clothing/CustomClothingManager.CustomClothingManager_C";

/// Default linear RGB colors when no customization override exists.
pub const DEFAULT_SLOT_COLORS: [[f32; 3]; 3] = [[1.0, 1.0, 1.0]; 3];

/// Fallback linear color palette matching cozy LUTT swatch defaults when live
/// `ColorPalette_Default.Colors` has not yet been sampled from UE5.
pub const FALLBACK_COLOR_PALETTE: &[[f32; 3]] = &[
    [0.85, 0.16, 0.16], // Festive Red
    [0.14, 0.45, 0.22], // Pine Green
    [0.14, 0.34, 0.72], // Winter Blue
    [0.95, 0.72, 0.16], // Warm Gold
    [0.94, 0.92, 0.88], // Snow Cream
    [0.18, 0.16, 0.20], // Charcoal Coat
    [0.72, 0.30, 0.56], // Berry Plum
    [0.24, 0.68, 0.68], // Frost Teal
    [0.86, 0.44, 0.18], // Gingerbread Orange
    [0.54, 0.36, 0.22], // Cocoa Brown
    [0.96, 0.64, 0.72], // Blossom Pink
    [0.48, 0.38, 0.78], // Twilight Lavender
];

/// All 36 verified shipping clothing assets in Steam Build `3419910` (`(asset_path, section)`).
///
/// Counts: Body (`0`) = 11 (5 `CI_*`, 4 `CL_*`, 2 `PDA_CL_*`), Neck (`1`) = 11 (3 `CI_*`, 8 `CL_*`),
/// Head (`2`) = 14 (3 `CI_*`, 11 `CL_*`), 36 total clothing assets.
pub const ALL_CLOTHING_ASSETS: &[(&str, u8)] = lutt_protocol::ALL_CLOTHING_ITEM_PATHS;

/// Default 3-slot starter outfit (`CI_Body_DEFAULT` white coat) used for newly spawned remote
/// proxies before their first `PlayerOutfit` packet arrives so proxies are never naked.
pub fn default_starter_outfit() -> [Option<OutfitSlot>; 3] {
    [
        Some(OutfitSlot {
            asset_path: ALL_CLOTHING_ASSETS[0].0.to_string(),
            colors: DEFAULT_SLOT_COLORS,
        }),
        None,
        None,
    ]
}

/// Find the closest palette index in `palette` (or `FALLBACK_COLOR_PALETTE`) to linear `rgb`.
pub fn find_nearest_palette_index(palette: &[[f32; 3]], rgb: [f32; 3]) -> i32 {
    let list = if palette.is_empty() {
        FALLBACK_COLOR_PALETTE
    } else {
        palette
    };
    let c = sanitize_rgb(rgb);
    let mut best_idx = 0i32;
    let mut best_dist = f32::MAX;
    for (idx, p) in list.iter().enumerate() {
        let dr = c[0] - p[0];
        let dg = c[1] - p[1];
        let db = c[2] - p[2];
        let d2 = dr * dr + dg * dg + db * db;
        if d2 < best_dist {
            best_dist = d2;
            best_idx = idx as i32;
        }
    }
    best_idx
}

/// Pack UE5 `S_ClothingSlot` (`56` bytes) at the verified / reflected field offsets:
/// `ClothingAsset` (`*mut UObject`, 8B @ `asset_off`), `CustomColor1..3` (`FLinearColor`, 16B each).
pub fn pack_s_clothing_slot_bytes(
    asset_ptr: usize,
    colors: &[[f32; 3]; 3],
    offsets: (usize, usize, usize, usize),
) -> [u8; 56] {
    let mut buf = [0u8; 56];
    let (off_asset, off_c1, off_c2, off_c3) = offsets;
    if off_asset + 8 <= 56 {
        buf[off_asset..off_asset + 8].copy_from_slice(&(asset_ptr as u64).to_ne_bytes());
    }
    for (idx, off) in [off_c1, off_c2, off_c3].iter().enumerate() {
        if *off + 16 <= 56 {
            let clean = sanitize_rgb(colors[idx]);
            let lin = FLinearColor {
                r: clean[0],
                g: clean[1],
                b: clean[2],
                a: 1.0,
            };
            let bytes = unsafe {
                core::slice::from_raw_parts((&lin as *const FLinearColor) as *const u8, 16)
            };
            buf[*off..*off + 16].copy_from_slice(bytes);
        }
    }
    buf
}

/// Result of applying a 3-slot outfit payload onto a character's `CustomClothingManager`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OutfitApplyReport {
    pub slots_attempted: u8,
    pub slots_applied: u8,
    pub slots_cleared: u8,
    pub meshes_bound: u8,
    pub colors_applied: u8,
    pub mid_color_overrides: u8,
    pub rejected_paths: Vec<String>,
    pub ok: bool,
}

/// Read-only telemetry snapshot for RPC diagnostics and tests.
#[derive(Debug, Clone, Default, Serialize)]
pub struct OutfitSyncSnapshot {
    pub in_session: bool,
    pub local_peer_id: PeerId,
    pub wardrobe_open: bool,
    pub local_slots: [Option<OutfitSlot>; 3],
    pub remote_peer_count: usize,
    pub remote_outfits: BTreeMap<PeerId, [Option<OutfitSlot>; 3]>,
    pub pending_proxy_applies: usize,
    pub broadcasts_sent: u64,
    pub remote_updates_received: u64,
    pub local_pe_events_captured: u64,
    pub palette_color_count: usize,
    pub catalog_total_items: usize,
    pub catalog_ci_items: usize,
    pub last_local_apply: Option<OutfitApplyReport>,
}

/// Canonicalize a full path, package path (without `.Asset`), or leaf stem against `ALL_CLOTHING_ASSETS`.
pub fn canonicalize_clothing_path(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    for (path, _) in ALL_CLOTHING_ASSETS {
        if *path == trimmed {
            return Some(*path);
        }
        let pkg = path.split('.').next().unwrap_or(path);
        if pkg == trimmed {
            return Some(*path);
        }
        let leaf = pkg.rsplit('/').next().unwrap_or(pkg);
        if leaf == trimmed {
            return Some(*path);
        }
    }
    None
}

/// Resolve the `Enum_ClothingBodySection` (`0 = Body`, `1 = Neck`, `2 = Head`) for an asset path.
pub fn clothing_section_for_asset(raw: &str) -> Option<u8> {
    let trimmed = raw.trim();
    if let Some(canon) = canonicalize_clothing_path(trimmed) {
        return ALL_CLOTHING_ASSETS
            .iter()
            .find(|(p, _)| *p == canon)
            .map(|(_, s)| *s);
    }
    if !is_valid_clothing_asset_path(trimmed) {
        return None;
    }
    if trimmed.contains("/Body/") {
        Some(SECTION_BODY)
    } else if trimmed.contains("/Neck/") {
        Some(SECTION_NECK)
    } else if trimmed.contains("/Head/") {
        Some(SECTION_HEAD)
    } else {
        None
    }
}

/// Returns `true` iff `raw` matches one of the 36 verified shipping clothing assets.
pub fn is_known_clothing_asset(raw: &str) -> bool {
    canonicalize_clothing_path(raw).is_some()
}

/// Clamp a single linear RGB color triplet into finite `[0.0, 1.0]`.
#[inline]
pub fn sanitize_rgb(rgb: [f32; 3]) -> [f32; 3] {
    [
        if rgb[0].is_finite() { rgb[0].clamp(0.0, 1.0) } else { 1.0 },
        if rgb[1].is_finite() { rgb[1].clamp(0.0, 1.0) } else { 1.0 },
        if rgb[2].is_finite() { rgb[2].clamp(0.0, 1.0) } else { 1.0 },
    ]
}

/// Resolve a zero-based index into `ColorPalette_Default.Colors`, falling back to `fallback_rgb`.
pub fn resolve_palette_color(palette: &[[f32; 3]], index: i32, fallback_rgb: [f32; 3]) -> [f32; 3] {
    if index >= 0 {
        if let Some(&c) = palette.get(index as usize) {
            return sanitize_rgb(c);
        }
        if let Some(&c) = FALLBACK_COLOR_PALETTE.get(index as usize) {
            return sanitize_rgb(c);
        }
    }
    sanitize_rgb(fallback_rgb)
}

/// Validate and normalize a single `OutfitSlot` for `section` (`0..=2`).
pub fn sanitize_outfit_slot(section: u8, slot: OutfitSlot) -> Result<OutfitSlot, String> {
    if section > SECTION_HEAD {
        return Err(format!("invalid clothing section {section} (expected 0..=2)"));
    }
    let resolved_path = if let Some(canon) = canonicalize_clothing_path(&slot.asset_path) {
        canon.to_string()
    } else if is_valid_clothing_asset_path(&slot.asset_path) {
        slot.asset_path.trim().to_string()
    } else {
        return Err(format!(
            "rejected clothing asset path '{}' (must be /Game/Blueprints/Clothing/ClothingItems/.../CL_*, CI_*, or PDA_CL_*)",
            slot.asset_path
        ));
    };
    if let Some(expected_sec) = clothing_section_for_asset(&resolved_path) {
        if expected_sec != section {
            return Err(format!(
                "clothing asset '{}' belongs to section {expected_sec}, not {section}",
                resolved_path
            ));
        }
    }
    Ok(OutfitSlot {
        asset_path: resolved_path,
        colors: [
            sanitize_rgb(slot.colors[0]),
            sanitize_rgb(slot.colors[1]),
            sanitize_rgb(slot.colors[2]),
        ],
    })
}

/// Validate and sanitize an incoming 3-slot remote outfit payload. Invalid slots are dropped to `None`.
pub fn sanitize_outfit_slots(slots: [Option<OutfitSlot>; 3]) -> [Option<OutfitSlot>; 3] {
    let mut out: [Option<OutfitSlot>; 3] = [None, None, None];
    for (idx, maybe_slot) in slots.into_iter().enumerate() {
        if let Some(slot) = maybe_slot {
            if let Ok(clean) = sanitize_outfit_slot(idx as u8, slot) {
                out[idx] = Some(clean);
            }
        }
    }
    out
}

/// Manages 2..8-player 3-slot (`Body`/`Neck`/`Head`) outfit + 3-color customization sync
/// and `UI_ClothingSelect_C` wardrobe-visibility tracking.
pub struct OutfitSyncManager {
    in_session: bool,
    local_peer_id: PeerId,
    local_zone: String,
    local_settled: bool,
    pending_zone_reassert: bool,
    wardrobe_open: bool,
    local_slots: [Option<OutfitSlot>; 3],
    last_broadcast_slots: Option<[Option<OutfitSlot>; 3]>,
    local_dirty: bool,
    local_override_active: bool,
    is_replaying: bool,
    sample_accum_secs: f32,
    wardrobe_accum_secs: f32,
    palette_colors: Vec<[f32; 3]>,
    remote_outfits: HashMap<PeerId, [Option<OutfitSlot>; 3]>,
    pending_proxy_outfits: HashMap<PeerId, [Option<OutfitSlot>; 3]>,
    broadcasts_sent: u64,
    remote_updates_received: u64,
    local_pe_events_captured: u64,
    last_local_apply: Option<OutfitApplyReport>,
}

impl Default for OutfitSyncManager {
    fn default() -> Self {
        Self {
            in_session: false,
            local_peer_id: 0,
            local_zone: String::new(),
            local_settled: false,
            pending_zone_reassert: false,
            wardrobe_open: false,
            local_slots: [None, None, None],
            last_broadcast_slots: None,
            local_dirty: false,
            local_override_active: false,
            is_replaying: false,
            sample_accum_secs: 0.0,
            wardrobe_accum_secs: 0.0,
            palette_colors: FALLBACK_COLOR_PALETTE.to_vec(),
            remote_outfits: HashMap::new(),
            pending_proxy_outfits: HashMap::new(),
            broadcasts_sent: 0,
            remote_updates_received: 0,
            local_pe_events_captured: 0,
            last_local_apply: None,
        }
    }
}

impl OutfitSyncManager {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn set_session(&mut self, in_session: bool, local_peer_id: PeerId) {
        let entering = in_session && !self.in_session;
        let peer_changed = self.in_session && in_session && self.local_peer_id != local_peer_id;
        self.in_session = in_session;
        self.local_peer_id = local_peer_id;
        if !in_session {
            self.remote_outfits.clear();
            self.pending_proxy_outfits.clear();
            self.last_broadcast_slots = None;
            self.local_dirty = false;
            self.pending_zone_reassert = false;
            self.wardrobe_open = false;
        } else if entering || peer_changed {
            if peer_changed {
                self.remote_outfits.clear();
                self.pending_proxy_outfits.clear();
            }
            self.local_dirty = true;
            self.last_broadcast_slots = None;
            self.sample_accum_secs = 1.0;
        }
    }

    /// Tracks local zone transitions and schedules an immediate local outfit + custom RGB
    /// re-assert and broadcast once the new zone settles.
    pub fn set_local_zone(&mut self, location_id: &str, settled: bool) {
        let trimmed = location_id.trim();
        let zone_changed = !trimmed.is_empty() && self.local_zone != trimmed;
        if !trimmed.is_empty() {
            self.local_zone = trimmed.to_string();
        }
        let became_settled = settled && !self.local_settled;
        self.local_settled = settled;
        if zone_changed {
            self.pending_zone_reassert = true;
            self.local_dirty = true;
        }
        if settled && (self.pending_zone_reassert || (became_settled && self.local_dirty)) {
            self.local_dirty = true;
            self.last_broadcast_slots = None;
            self.sample_accum_secs = 1.0;
        }
    }

    pub fn on_peer_connected(
        &mut self,
        peer_id: PeerId,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        if !self.in_session || peer_id == self.local_peer_id {
            return;
        }
        out_msgs.push((
            Some(peer_id),
            NetMessage::PlayerOutfit {
                peer_id: self.local_peer_id,
                slots: self.local_slots.clone(),
            },
        ));
        self.broadcasts_sent = self.broadcasts_sent.saturating_add(1);
    }

    pub fn on_peer_disconnected(&mut self, peer_id: PeerId) {
        self.remote_outfits.remove(&peer_id);
        self.pending_proxy_outfits.remove(&peer_id);
    }

    /// Observe local clothing and wardrobe `ProcessEvent` signals (never suppresses local calls).
    pub fn on_process_event(
        &mut self,
        g: &EngineGlobals,
        obj: *mut c_void,
        func_name: &str,
        parms: *mut c_void,
    ) -> bool {
        if self.is_replaying || obj.is_null() {
            return false;
        }
        match func_name {
            "ClothingItemChanged" | "ClothingCustomizationChanged" => {
                self.local_pe_events_captured = self.local_pe_events_captured.saturating_add(1);
                self.local_dirty = true;
                self.local_override_active = false;
                if !parms.is_null() {
                    unsafe {
                        self.try_capture_clothing_event_parms(
                            g,
                            obj as *mut UObject,
                            func_name,
                            parms,
                        );
                    }
                }
            }
            "SetSelfSlotClothingItem"
            | "ClearSelfSlotClothingItem"
            | "ChangeSectionColor"
            | "SetClothingItem" => {
                // Only capture changes originating on the local player's CustomClothingManager.
                if unsafe { is_local_player_clothing_manager(g, obj as *mut UObject) } {
                    self.local_pe_events_captured = self.local_pe_events_captured.saturating_add(1);
                    self.local_dirty = true;
                    self.local_override_active = false;
                }
            }
            "Construct" | "Destruct" | "SetVisibility" | "OnOpened" | "OnClosed" => {
                if unsafe { object_class_name_is(g, obj as *mut UObject, "UI_ClothingSelect_C") } {
                    self.wardrobe_accum_secs = 1.0;
                }
            }
            _ => {}
        }
        false
    }

    pub fn tick(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) {
        let dt = crate::sync::sanitize_dt(dt, 0.25);
        self.sample_accum_secs += dt;
        self.wardrobe_accum_secs += dt;

        // Post-travel settle re-assert: immediately re-broadcast local outfit + custom RGB
        // (and re-apply overrides onto the local character if set) once settled in the new zone.
        if self.in_session && self.local_settled && self.pending_zone_reassert {
            self.pending_zone_reassert = false;
            self.local_dirty = true;
            self.last_broadcast_slots = None;
            self.sample_accum_secs = 1.0;
            if let Some(g_ref) = g {
                if self.local_override_active && self.local_slots.iter().any(Option::is_some) {
                    let mut rep = OutfitApplyReport::default();
                    self.is_replaying = true;
                    unsafe {
                        if let Some(pawn) = resolve_local_pawn(g_ref) {
                            with_mod_call_guard(|| {
                                apply_outfit_to_actor_inner(g_ref, pawn, &self.local_slots, &mut rep);
                            });
                        }
                    }
                    self.is_replaying = false;
                    self.last_local_apply = Some(rep);
                }
            }
        }

        if let Some(g) = g {
            if self.wardrobe_accum_secs >= 0.25 {
                self.wardrobe_accum_secs = 0.0;
                self.wardrobe_open = unsafe { detect_wardrobe_visible(g) };
            }

            if self.in_session && (self.local_dirty || self.sample_accum_secs >= 0.50) {
                self.sample_accum_secs = 0.0;
                unsafe {
                    if let Some(live_palette) = read_live_color_palette(g) {
                        if !live_palette.is_empty() {
                            self.palette_colors = live_palette;
                        }
                    }
                    if !self.local_override_active {
                        if let Some(sampled) = read_local_outfit_from_ue(g, &self.palette_colors) {
                            if sampled != self.local_slots {
                                self.local_slots = sampled;
                                self.local_dirty = true;
                            }
                        }
                    }
                }
            }
        }

        if self.in_session {
            let changed = self.last_broadcast_slots.as_ref() != Some(&self.local_slots);
            if self.local_dirty || changed {
                self.local_dirty = false;
                self.last_broadcast_slots = Some(self.local_slots.clone());
                out_msgs.push((
                    None,
                    NetMessage::PlayerOutfit {
                        peer_id: self.local_peer_id,
                        slots: self.local_slots.clone(),
                    },
                ));
                self.broadcasts_sent = self.broadcasts_sent.saturating_add(1);
            }
        }
    }

    pub fn on_remote_outfit(&mut self, from: PeerId, slots: [Option<OutfitSlot>; 3]) -> bool {
        if from == self.local_peer_id {
            return false;
        }
        let clean = sanitize_outfit_slots(slots);
        self.remote_outfits.insert(from, clean.clone());
        self.pending_proxy_outfits.insert(from, clean);
        self.remote_updates_received = self.remote_updates_received.saturating_add(1);
        true
    }

    pub fn take_pending_proxy_outfit(&mut self, peer_id: PeerId) -> Option<[Option<OutfitSlot>; 3]> {
        self.pending_proxy_outfits.remove(&peer_id)
    }

    pub fn peer_outfit(&self, peer_id: PeerId) -> Option<&[Option<OutfitSlot>; 3]> {
        if let Some(slots) = self.remote_outfits.get(&peer_id) {
            return Some(slots);
        }
        if peer_id == self.local_peer_id && self.local_slots.iter().any(Option::is_some) {
            return Some(&self.local_slots);
        }
        None
    }

    /// Directly apply a 3-slot outfit payload onto a remote proxy actor's `CustomClothingManager`.
    ///
    /// Because remote proxies are unregistered from `BP_GlobalClothingManager_C`, invoking
    /// `SetSelfSlotClothingItem` / `ClearSelfSlotClothingItem` / `ChangeSectionColor` and MID
    /// `CustomColor1..3` overrides on the proxy never mutates the local player's wardrobe.
    pub fn apply_outfit_to_proxy_actor(
        g: &EngineGlobals,
        proxy_actor: *mut UObject,
        slots: &[Option<OutfitSlot>; 3],
    ) -> OutfitApplyReport {
        let mut report = OutfitApplyReport::default();
        if proxy_actor.is_null() || !is_readable_range(proxy_actor as usize, size_of::<UObject>()) {
            return report;
        }
        unsafe {
            with_mod_call_guard(|| {
                apply_outfit_to_actor_inner(g, proxy_actor, slots, &mut report);
            });
        }
        report
    }

    /// Override a local clothing slot (used by RPC verification & testing), optionally pushing
    /// to the live local character and broadcasting `PlayerOutfit` to all session peers.
    pub fn set_local_outfit_override(
        &mut self,
        g: Option<&EngineGlobals>,
        section: u8,
        slot: Option<OutfitSlot>,
        out_msgs: &mut Vec<(Option<PeerId>, NetMessage)>,
    ) -> Result<(), String> {
        if section > SECTION_HEAD {
            return Err(format!("invalid clothing section {section} (expected 0=Body, 1=Neck, 2=Head)"));
        }
        let clean_slot = match slot {
            Some(s) => Some(sanitize_outfit_slot(section, s)?),
            None => None,
        };
        self.local_slots[section as usize] = clean_slot;
        self.local_override_active = true;
        self.local_dirty = false;

        if let Some(g) = g {
            self.is_replaying = true;
            unsafe {
                if let Some(local_pawn) = resolve_local_pawn(g) {
                    let rep = Self::apply_outfit_to_proxy_actor(g, local_pawn, &self.local_slots);
                    self.last_local_apply = Some(rep);
                }
            }
            self.is_replaying = false;
        }

        if self.in_session {
            self.last_broadcast_slots = Some(self.local_slots.clone());
            out_msgs.push((
                None,
                NetMessage::PlayerOutfit {
                    peer_id: self.local_peer_id,
                    slots: self.local_slots.clone(),
                },
            ));
            self.broadcasts_sent = self.broadcasts_sent.saturating_add(1);
        }
        Ok(())
    }

    pub fn is_wardrobe_open(&self) -> bool {
        self.wardrobe_open
    }

    pub fn snapshot(&self) -> OutfitSyncSnapshot {
        let ci_count = ALL_CLOTHING_ASSETS
            .iter()
            .filter(|(p, _)| {
                let leaf = p.rsplit('/').next().unwrap_or(p);
                leaf.starts_with("CI_")
            })
            .count();
        OutfitSyncSnapshot {
            in_session: self.in_session,
            local_peer_id: self.local_peer_id,
            wardrobe_open: self.wardrobe_open,
            local_slots: self.local_slots.clone(),
            remote_peer_count: self.remote_outfits.len(),
            remote_outfits: self
                .remote_outfits
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect(),
            pending_proxy_applies: self.pending_proxy_outfits.len(),
            broadcasts_sent: self.broadcasts_sent,
            remote_updates_received: self.remote_updates_received,
            local_pe_events_captured: self.local_pe_events_captured,
            palette_color_count: self.palette_colors.len(),
            catalog_total_items: ALL_CLOTHING_ASSETS.len(),
            catalog_ci_items: ci_count,
            last_local_apply: self.last_local_apply.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Live UE 5.4.4 Reflection & CustomClothingManager Bridge
// ---------------------------------------------------------------------------

impl OutfitSyncManager {
    unsafe fn try_capture_clothing_event_parms(
        &mut self,
        g: &EngineGlobals,
        obj: *mut UObject,
        func_name: &str,
        parms: *mut c_void,
    ) {
        let Some(func) = ue_ui::find_fn_on_obj(g, obj, func_name) else {
            return;
        };
        let Some(pool) = global_name_pool(g) else {
            return;
        };
        let mut section: Option<u8> = None;
        let mut asset_obj: Option<*mut UObject> = None;
        let mut color_slot: Option<i32> = None;
        let mut color_val: Option<[f32; 3]> = None;

        let mut field = (*func).base.child_properties;
        while !field.is_null() {
            if !is_readable_range(field as usize, size_of::<FProperty>()) {
                break;
            }
            let prop = &*(field as *const FProperty);
            let off = prop.offset_internal.max(0) as usize;
            let prop_name = pool.resolve_name(prop.base.name_private).unwrap_or_default();
            let prop_class_name = if !prop.base.class_private.is_null()
                && is_readable_range(prop.base.class_private as usize, 64)
            {
                pool.resolve_name((*prop.base.class_private).name)
            } else {
                None
            };
            let is_obj_prop = matches!(
                prop_class_name.as_deref(),
                Some("ObjectProperty" | "ClassProperty" | "ObjectPropertyBase")
            );
            let is_struct_prop = prop_class_name.as_deref() == Some("StructProperty");

            if is_struct_prop && prop.element_size == 56 && (prop_name == "SlotConfig" || prop_name == "Slot") {
                if is_readable_range(parms as usize + off, 56) {
                    let (off_a, off_c1, off_c2, off_c3) =
                        resolve_s_clothing_slot_offsets(g, field as *const FProperty);
                    let base = (parms as *const u8).add(off);
                    let p = core::ptr::read_unaligned(base.add(off_a) as *const *mut UObject);
                    if !p.is_null() && is_readable_range(p as usize, size_of::<UObject>()) {
                        asset_obj = Some(p);
                    }
                    let c1 = core::ptr::read_unaligned(base.add(off_c1) as *const FLinearColor);
                    let _c2 = core::ptr::read_unaligned(base.add(off_c2) as *const FLinearColor);
                    let _c3 = core::ptr::read_unaligned(base.add(off_c3) as *const FLinearColor);
                    if c1.r.is_finite() && c1.g.is_finite() && c1.b.is_finite() {
                        color_slot = Some(0);
                        color_val = Some(sanitize_rgb([c1.r, c1.g, c1.b]));
                    }
                }
            } else if is_obj_prop {
                if is_readable_range(parms as usize + off, size_of::<*mut UObject>()) {
                    let p = core::ptr::read_unaligned(
                        (parms as *const u8).add(off) as *const *mut UObject,
                    );
                    if !p.is_null() && is_readable_range(p as usize, size_of::<UObject>()) {
                        asset_obj = Some(p);
                    }
                }
            } else if prop.element_size == 1
                && (prop_name.contains("Section")
                    || prop_name.contains("Slot")
                    || prop_name.contains("Body"))
            {
                if is_readable_range(parms as usize + off, 1) {
                    let v = *((parms as *const u8).add(off));
                    if v <= SECTION_HEAD {
                        section = Some(v);
                    }
                }
            } else if prop.element_size == 4
                && (prop_name.contains("ColorIndex")
                    || prop_name.contains("SlotIndex")
                    || prop_name.contains("Index"))
            {
                if is_readable_range(parms as usize + off, 4) {
                    let v = core::ptr::read_unaligned((parms as *const u8).add(off) as *const i32);
                    color_slot = Some(v);
                }
            } else if prop.element_size == size_of::<FLinearColor>() as i32
                && prop_name.contains("Color")
            {
                if is_readable_range(parms as usize + off, size_of::<FLinearColor>()) {
                    let c = core::ptr::read_unaligned(
                        (parms as *const u8).add(off) as *const FLinearColor,
                    );
                    color_val = Some(sanitize_rgb([c.r, c.g, c.b]));
                }
            }
            field = (*field).next;
        }

        if let Some(asset_ptr) = asset_obj {
            if let Some(path) = resolve_uobject_clothing_path(g, asset_ptr) {
                let sec = section.or_else(|| clothing_section_for_asset(&path));
                if let Some(sec) = sec {
                    if (sec as usize) < 3 {
                        let colors = self.local_slots[sec as usize]
                            .as_ref()
                            .map(|s| s.colors)
                            .unwrap_or(DEFAULT_SLOT_COLORS);
                        self.local_slots[sec as usize] = Some(OutfitSlot {
                            asset_path: path,
                            colors,
                        });
                    }
                }
            }
        }
        if let (Some(sec), Some(rgb)) = (section, color_val) {
            if let Some(slot) = self.local_slots.get_mut(sec as usize).and_then(|s| s.as_mut()) {
                let cidx = color_slot.unwrap_or(0).clamp(0, 2) as usize;
                slot.colors[cidx] = rgb;
            }
        }
    }
}

unsafe fn object_class_name_is(g: &EngineGlobals, obj: *mut UObject, expected: &str) -> bool {
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        return false;
    }
    let cls = (*obj).class_private;
    if cls.is_null() || !is_readable_range(cls as usize, size_of::<UObject>()) {
        return false;
    }
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    pool.resolve_name((*cls).base.base.base.name_private).as_deref() == Some(expected)
}

unsafe fn resolve_local_pawn(g: &EngineGlobals) -> Option<*mut UObject> {
    let world = ue_ui::get_live_gworld(g)?;
    let pc = ue_ui::get_primary_player_controller(g, world)?;
    if let Some(pawn) = ue_ui::read_obj_prop(g, pc, "AcknowledgedPawn")
        .or_else(|| ue_ui::read_obj_prop(g, pc, "Pawn"))
    {
        return Some(pawn);
    }
    if let Some(func) = ue_ui::find_fn_on_obj(g, pc, "K2_GetPawn") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, pc, func).is_ok() {
            if let Some(pawn) = p.read_prop::<*mut UObject>(g, func, "ReturnValue") {
                if !pawn.is_null() && is_readable_range(pawn as usize, size_of::<UObject>()) {
                    return Some(pawn);
                }
            }
        }
    }
    None
}

unsafe fn is_local_player_clothing_manager(g: &EngineGlobals, comp: *mut UObject) -> bool {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return false;
    }
    let Some(local_pawn) = resolve_local_pawn(g) else {
        return false;
    };
    if ue_ui::read_obj_prop(g, local_pawn, "CustomClothingManager") == Some(comp) {
        return true;
    }
    (*comp).outer_private == local_pawn
}

/// Detect whether any live `UI_ClothingSelect_C` wardrobe widget is currently visible on screen.
unsafe fn detect_wardrobe_visible(g: &EngineGlobals) -> bool {
    for widget in ue_ui::find_live_objects_by_class(g, "UI_ClothingSelect_C") {
        if let Some(vis) = ue_ui::get_widget_visibility(g, widget) {
            if vis == slate_visibility::VISIBLE
                || vis == slate_visibility::HIT_TEST_INVISIBLE
                || vis == slate_visibility::SELF_HIT_TEST_INVISIBLE
            {
                if let Some(is_vis_fn) = ue_ui::find_fn_on_obj(g, widget, "IsVisible") {
                    let mut p = ue_ui::DynParams::new();
                    if p.call(g, widget, is_vis_fn).is_ok() {
                        if let Some(v) = p.read_prop::<u8>(g, is_vis_fn, "ReturnValue") {
                            if v != 0 {
                                return true;
                            }
                            continue;
                        }
                    }
                }
                return true;
            }
        }
    }
    false
}

/// Resolve a live UE clothing DataAsset pointer to its canonical `/Game/Blueprints/Clothing/...` path.
unsafe fn resolve_uobject_clothing_path(g: &EngineGlobals, obj: *mut UObject) -> Option<String> {
    if obj.is_null() || !is_readable_range(obj as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let leaf = pool.resolve_name((*obj).name_private)?;
    if let Some(canon) = canonicalize_clothing_path(&leaf) {
        return Some(canon.to_string());
    }
    let mut outer = (*obj).outer_private;
    let mut hops = 0usize;
    while !outer.is_null() && hops < 8 && is_readable_range(outer as usize, size_of::<UObject>()) {
        if let Some(oname) = pool.resolve_name((*outer).name_private) {
            if oname.starts_with("/Game/") {
                let candidate = format!("{oname}.{leaf}");
                if let Some(canon) = canonicalize_clothing_path(&candidate) {
                    return Some(canon.to_string());
                }
                if is_valid_clothing_asset_path(&candidate) {
                    return Some(candidate);
                }
            }
        }
        outer = (*outer).outer_private;
        hops += 1;
    }
    None
}

/// Read `ColorPalette_Default.Colors` (`TArray<FLinearColor>` or `TArray<FColor>`).
unsafe fn read_live_color_palette(g: &EngineGlobals) -> Option<Vec<[f32; 3]>> {
    let mut palette_obj = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        PATH_COLOR_PALETTE_DEFAULT,
        false,
    );
    if palette_obj.is_null() {
        palette_obj = static_load_object(
            g,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            PATH_COLOR_PALETTE_DEFAULT,
        );
    }
    if palette_obj.is_null() || !is_readable_range(palette_obj as usize, size_of::<UObject>()) {
        return None;
    }
    let cls = (*palette_obj).class_private;
    if cls.is_null() {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*cls).base, pool, "Colors")
        .or_else(|| resolve_property_offset(&(*cls).base, pool, "PaletteColors"))?;
    let arr = core::ptr::read_unaligned(
        (palette_obj as *const u8).add(info.offset) as *const TArray<FLinearColor>,
    );
    let len = arr.len().min(256);
    if len == 0 || arr.data.is_null() {
        return None;
    }
    if !is_readable_range(arr.data as usize, len * size_of::<FLinearColor>()) {
        return None;
    }
    let slice = core::slice::from_raw_parts(arr.data, len);
    Some(slice.iter().map(|c| sanitize_rgb([c.r, c.g, c.b])).collect())
}

/// Sample the local player's 3-slot outfit from `CustomClothingManager` or `Save_User_C` GVAS.
unsafe fn read_local_outfit_from_ue(
    g: &EngineGlobals,
    palette: &[[f32; 3]],
) -> Option<[Option<OutfitSlot>; 3]> {
    let mut out: [Option<OutfitSlot>; 3] = [None, None, None];
    let mut found_any = false;

    if let Some(local_pawn) = resolve_local_pawn(g) {
        if let Some(cm) = ue_ui::read_obj_prop(g, local_pawn, "CustomClothingManager") {
            for sec in 0u8..3 {
                if let Some(asset_obj) = query_clothing_manager_slot(g, cm, sec) {
                    if let Some(path) = resolve_uobject_clothing_path(g, asset_obj) {
                        let colors = read_slot_colors_from_cm(g, cm, sec, palette)
                            .unwrap_or(DEFAULT_SLOT_COLORS);
                        out[sec as usize] = Some(OutfitSlot {
                            asset_path: path,
                            colors,
                        });
                        found_any = true;
                    }
                }
            }
        }
    }

    if found_any {
        return Some(out);
    }

    // Fallback: read active `user_0.sav` GVAS clothing map if live CustomClothingManager getter is absent.
    read_local_outfit_from_active_gvas(palette)
}

unsafe fn query_clothing_manager_slot(
    g: &EngineGlobals,
    cm: *mut UObject,
    section: u8,
) -> Option<*mut UObject> {
    for fn_name in [
        "GetSelfSlotClothingItem",
        "GetSlotClothingItem",
        "GetClothingItemInSection",
        "GetEquippedClothingItem",
    ] {
        if let Some(func) = ue_ui::find_fn_on_obj(g, cm, fn_name) {
            let mut p = ue_ui::DynParams::new();
            let wrote = write_u8_any(&mut p, g, func, &["Section", "BodySection", "Slot", "InSection"], section);
            if wrote && p.call(g, cm, func).is_ok() {
                if let Some(obj) = read_obj_any(&p, g, func, &["ReturnValue", "ClothingItem", "Item", "OutItem"]) {
                    if !obj.is_null() && is_readable_range(obj as usize, size_of::<UObject>()) {
                        return Some(obj);
                    }
                }
            }
        }
    }
    None
}

unsafe fn read_slot_colors_from_cm(
    g: &EngineGlobals,
    cm: *mut UObject,
    section: u8,
    palette: &[[f32; 3]],
) -> Option<[[f32; 3]; 3]> {
    let mut colors = DEFAULT_SLOT_COLORS;
    let mut found = false;
    for fn_name in ["GetSectionColor", "GetSlotColor", "GetCustomColor"] {
        if let Some(func) = ue_ui::find_fn_on_obj(g, cm, fn_name) {
            for color_idx in 0i32..3 {
                let mut p = ue_ui::DynParams::new();
                let w1 = write_u8_any(&mut p, g, func, &["Section", "BodySection", "Slot"], section);
                let w2 = write_i32_any(
                    &mut p,
                    g,
                    func,
                    &["ColorIndex", "SlotIndex", "Index", "Channel"],
                    color_idx,
                );
                if w1 && w2 && p.call(g, cm, func).is_ok() {
                    if let Some(c) = p.read_prop::<FLinearColor>(g, func, "ReturnValue") {
                        colors[color_idx as usize] = sanitize_rgb([c.r, c.g, c.b]);
                        found = true;
                    } else if let Some(idx) = p.read_prop::<i32>(g, func, "ReturnValue") {
                        colors[color_idx as usize] =
                            resolve_palette_color(palette, idx, DEFAULT_SLOT_COLORS[color_idx as usize]);
                        found = true;
                    }
                }
            }
            if found {
                return Some(colors);
            }
        }
    }
    None
}

/// Read `ClothingSectionToSlotMap` & `ClothingCustomizations` from the active `user_0.sav` via `lutt_gvas`.
fn read_local_outfit_from_active_gvas(palette: &[[f32; 3]]) -> Option<[Option<OutfitSlot>; 3]> {
    let save_dir = crate::sync::save_isolation::resolve_save_games_dir();
    let user_sav = if let Some(rel) = crate::sync::save_isolation::active_rel_prefix() {
        save_dir.join(rel).join("user_0.sav")
    } else {
        save_dir.join("user_0.sav")
    };
    let bytes = std::fs::read(&user_sav).ok()?;
    let gvas = lutt_gvas::decode(&bytes).ok()?;

    // Build customization index map: AssetPath -> [i32; 3] palette indices.
    let mut cust_indices: HashMap<String, [i32; 3]> = HashMap::new();
    if let Some(lutt_gvas::PropertyValue::Map { entries, .. }) =
        gvas.find_property("ClothingCustomizations").map(|p| &p.value)
    {
        for (k, v) in entries {
            let key_path = match k {
                lutt_gvas::PropertyValue::Object(s) | lutt_gvas::PropertyValue::Str(s) => {
                    s.as_str()
                }
                _ => continue,
            };
            if let lutt_gvas::PropertyValue::Struct(fields) = v {
                let mut idxs = [-1i32; 3];
                for f in fields {
                    let fname = f.name.as_str();
                    if fname.starts_with("Color1_") {
                        if let lutt_gvas::PropertyValue::Int32(i) = f.value {
                            idxs[0] = i;
                        }
                    } else if fname.starts_with("Color2_") {
                        if let lutt_gvas::PropertyValue::Int32(i) = f.value {
                            idxs[1] = i;
                        }
                    } else if fname.starts_with("Color3_") {
                        if let lutt_gvas::PropertyValue::Int32(i) = f.value {
                            idxs[2] = i;
                        }
                    }
                }
                cust_indices.insert(key_path.to_string(), idxs);
            }
        }
    }

    let mut out: [Option<OutfitSlot>; 3] = [None, None, None];
    let mut found = false;
    if let Some(lutt_gvas::PropertyValue::Map { entries, .. }) =
        gvas.find_property("ClothingSectionToSlotMap").map(|p| &p.value)
    {
        for (k, v) in entries {
            let sec = match k {
                lutt_gvas::PropertyValue::Byte(b) => *b,
                lutt_gvas::PropertyValue::ByteEnum(s) | lutt_gvas::PropertyValue::Enum(s) => {
                    let leaf = s.as_str().rsplit("::").next().unwrap_or(s.as_str());
                    match leaf {
                        "NewEnumerator0" | "Body" => SECTION_BODY,
                        "NewEnumerator1" | "Neck" => SECTION_NECK,
                        "NewEnumerator2" | "Head" => SECTION_HEAD,
                        _ => continue,
                    }
                }
                _ => continue,
            };
            if sec > SECTION_HEAD {
                continue;
            }
            if let lutt_gvas::PropertyValue::Struct(fields) = v {
                let mut asset_path = String::new();
                let mut fallback_colors = DEFAULT_SLOT_COLORS;
                for f in fields {
                    let fname = f.name.as_str();
                    if fname.starts_with("ClothingAsset_") {
                        if let lutt_gvas::PropertyValue::Object(s)
                        | lutt_gvas::PropertyValue::Str(s) = &f.value
                        {
                            asset_path = s.as_str().to_string();
                        }
                    } else if fname.starts_with("CustomColor1_") {
                        if let Some(rgb) = extract_gvas_linear_color(&f.value) {
                            fallback_colors[0] = rgb;
                        }
                    } else if fname.starts_with("CustomColor2_") {
                        if let Some(rgb) = extract_gvas_linear_color(&f.value) {
                            fallback_colors[1] = rgb;
                        }
                    } else if fname.starts_with("CustomColor3_") {
                        if let Some(rgb) = extract_gvas_linear_color(&f.value) {
                            fallback_colors[2] = rgb;
                        }
                    }
                }
                if !asset_path.is_empty() {
                    let mut final_colors = fallback_colors;
                    if let Some(idxs) = cust_indices.get(&asset_path) {
                        for i in 0..3 {
                            final_colors[i] =
                                resolve_palette_color(palette, idxs[i], fallback_colors[i]);
                        }
                    }
                    if let Ok(clean) = sanitize_outfit_slot(
                        sec,
                        OutfitSlot {
                            asset_path,
                            colors: final_colors,
                        },
                    ) {
                        out[sec as usize] = Some(clean);
                        found = true;
                    }
                }
            }
        }
    }
    found.then_some(out)
}

fn extract_gvas_linear_color(val: &lutt_gvas::PropertyValue) -> Option<[f32; 3]> {
    match val {
        lutt_gvas::PropertyValue::LinearColor([r, g, b, _]) => Some(sanitize_rgb([*r, *g, *b])),
        lutt_gvas::PropertyValue::Struct(fields) => {
            let mut rgb = [1.0f32; 3];
            let mut any = false;
            for f in fields {
                let v = match f.value {
                    lutt_gvas::PropertyValue::Float(x) => Some(x),
                    lutt_gvas::PropertyValue::Double(x) => Some(x as f32),
                    _ => None,
                };
                if let Some(v) = v {
                    match f.name.as_str() {
                        "R" => { rgb[0] = v; any = true; }
                        "G" => { rgb[1] = v; any = true; }
                        "B" => { rgb[2] = v; any = true; }
                        _ => {}
                    }
                }
            }
            any.then(|| sanitize_rgb(rgb))
        }
        _ => None,
    }
}

/// Resolve exact field offsets inside UE5 `S_ClothingSlot` (`56` bytes) from its `FStructProperty`,
/// falling back to the verified shipping offsets `(0, 8, 24, 40)`.
unsafe fn resolve_s_clothing_slot_offsets(
    g: &EngineGlobals,
    struct_prop: *const FProperty,
) -> (usize, usize, usize, usize) {
    let mut off_asset = 0usize;
    let mut off_c1 = 8usize;
    let mut off_c2 = 24usize;
    let mut off_c3 = 40usize;
    let Some(pool) = global_name_pool(g) else {
        return (off_asset, off_c1, off_c2, off_c3);
    };
    if struct_prop.is_null() || !is_readable_range(struct_prop as usize, 0x78) {
        return (off_asset, off_c1, off_c2, off_c3);
    }
    // UE 5.4.4 `FStructProperty::Struct` lives at `+0x70`.
    let script_struct =
        *((struct_prop as *const u8).add(0x70) as *const *const UScriptStruct);
    if script_struct.is_null() || !is_readable_range(script_struct as usize, size_of::<UScriptStruct>()) {
        return (off_asset, off_c1, off_c2, off_c3);
    }
    let mut field = (*script_struct).base.child_properties;
    while !field.is_null() && is_readable_range(field as usize, size_of::<FProperty>()) {
        let prop = &*(field as *const FProperty);
        if let Some(name) = pool.resolve_name(prop.base.name_private) {
            let off = prop.offset_internal.max(0) as usize;
            if name.starts_with("ClothingAsset_") {
                off_asset = off;
            } else if name.starts_with("CustomColor1_") {
                off_c1 = off;
            } else if name.starts_with("CustomColor2_") {
                off_c2 = off;
            } else if name.starts_with("CustomColor3_") {
                off_c3 = off;
            }
        }
        field = (*field).next;
    }
    (off_asset, off_c1, off_c2, off_c3)
}

unsafe fn section_mesh_component(
    g: &EngineGlobals,
    cm: *mut UObject,
    section: u8,
) -> Option<*mut UObject> {
    // Verified live property names on `CustomClothingManager_C`:
    // `Mesh_Body` (@176), `Mesh_Neck` (@184), `Mesh_Head` (@192).
    let prop_name = match section {
        SECTION_BODY => "Mesh_Body",
        SECTION_NECK => "Mesh_Neck",
        SECTION_HEAD => "Mesh_Head",
        _ => return None,
    };
    ue_ui::read_obj_prop(g, cm, prop_name)
}

unsafe fn mesh_component_has_asset(g: &EngineGlobals, mesh: *mut UObject) -> bool {
    ue_ui::read_obj_prop(g, mesh, "SkinnedAsset").is_some()
        || ue_ui::read_obj_prop(g, mesh, "SkeletalMesh").is_some()
        || ue_ui::read_obj_prop(g, mesh, "StaticMesh").is_some()
}

unsafe fn ensure_clothing_mesh_visible(g: &EngineGlobals, mesh: *mut UObject) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, mesh, "SetVisibility") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewVisibility", true);
        let _ = p.write_bool(g, f, "bPropagateToChildren", true);
        let _ = p.call(g, mesh, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, mesh, "SetHiddenInGame") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "NewHidden", false);
        let _ = p.write_bool(g, f, "bPropagateToChildren", true);
        let _ = p.call(g, mesh, f);
    }
}

unsafe fn ensure_clothing_manager_initialized(g: &EngineGlobals, cm: *mut UObject) {
    if ue_ui::read_obj_prop(g, cm, "CharacterMesh").is_none() {
        if let Some(f) = ue_ui::find_fn_on_obj(g, cm, "Find And Set Body Mesh") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, cm, f);
        }
    }
    let need_meshes = section_mesh_component(g, cm, SECTION_BODY).is_none()
        || section_mesh_component(g, cm, SECTION_NECK).is_none()
        || section_mesh_component(g, cm, SECTION_HEAD).is_none();
    if need_meshes {
        if let Some(f) = ue_ui::find_fn_on_obj(g, cm, "Find Or Create All Clothing Slot Meshes") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, cm, f);
        }
    }
}

unsafe fn find_or_create_section_mid(
    g: &EngineGlobals,
    cm: *mut UObject,
    section: u8,
    asset: *mut UObject,
) -> Option<*mut UObject> {
    let find_mid = |cm_obj: *mut UObject| -> Option<*mut UObject> {
        let f = ue_ui::find_fn_on_obj(g, cm_obj, "Find Dynamic Material For Section")?;
        let mut p = ue_ui::DynParams::new();
        if !p.write_prop::<u8>(g, f, "Section", section) {
            return None;
        }
        p.call(g, cm_obj, f).ok()?;
        let val = p.read_prop::<*mut UObject>(g, f, "Value")?;
        if !val.is_null() && is_readable_range(val as usize, size_of::<UObject>()) {
            Some(val)
        } else {
            None
        }
    };

    if let Some(mid) = find_mid(cm) {
        return Some(mid);
    }
    if !asset.is_null() {
        if let Some(create_fn) = ue_ui::find_fn_on_obj(g, cm, "CreateDynamicMaterialFromAsset") {
            let mut p = ue_ui::DynParams::new();
            let w1 = p.write_prop::<u8>(g, create_fn, "Section", section);
            let w2 = p.write_prop::<*mut UObject>(g, create_fn, "Asset", asset);
            if w1 && w2 {
                let _ = p.call(g, cm, create_fn);
            }
        }
    }
    find_mid(cm)
}

unsafe fn apply_outfit_to_actor_inner(
    g: &EngineGlobals,
    proxy_actor: *mut UObject,
    slots: &[Option<OutfitSlot>; 3],
    report: &mut OutfitApplyReport,
) {
    let Some(cm) = ue_ui::read_obj_prop(g, proxy_actor, "CustomClothingManager") else {
        logger::warn("OUTFIT_SYNC", "actor missing CustomClothingManager component");
        return;
    };

    // Ensure unregistered proxy clothing slot mesh components (`Mesh_Body`/`Mesh_Neck`/`Mesh_Head`) exist.
    ensure_clothing_manager_initialized(g, cm);

    let palette = read_live_color_palette(g).unwrap_or_else(|| FALLBACK_COLOR_PALETTE.to_vec());
    let mut non_default_expected = 0u8;
    let mut non_default_bound = 0u8;

    for (idx, maybe_slot) in slots.iter().enumerate() {
        let section = idx as u8;
        report.slots_attempted = report.slots_attempted.saturating_add(1);

        match maybe_slot {
            None => {
                // Verified live signature: `ClearSelfSlotClothingItem(Section: u8@0, Reason: FString@8)`.
                if let Some(clear_fn) = ue_ui::find_fn_on_obj(g, cm, "ClearSelfSlotClothingItem") {
                    let mut p = ue_ui::DynParams::new();
                    let w_sec = p.write_prop::<u8>(g, clear_fn, "Section", section);
                    let reason_guard = UeFString::from_str(FMemory::from_globals(g), "CoopClear").ok();
                    if let Some(ref rs) = reason_guard {
                        let _ = p.write_prop(g, clear_fn, "Reason", *rs.as_raw());
                    }
                    if w_sec && p.call(g, cm, clear_fn).is_ok() {
                        report.slots_cleared = report.slots_cleared.saturating_add(1);
                    }
                    drop(reason_guard);
                }
            }
            Some(slot) => {
                if !is_valid_clothing_asset_path(&slot.asset_path) {
                    report.rejected_paths.push(slot.asset_path.clone());
                    continue;
                }
                let load_path = canonicalize_clothing_path(&slot.asset_path)
                    .unwrap_or(slot.asset_path.as_str());
                let mut asset = static_find_object(
                    g,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    load_path,
                    false,
                );
                if asset.is_null() {
                    asset = static_load_object(
                        g,
                        core::ptr::null_mut(),
                        core::ptr::null_mut(),
                        load_path,
                    );
                }
                if asset.is_null() {
                    logger::warn("OUTFIT_SYNC", &format!("failed to load clothing asset: {load_path}"));
                    report.rejected_paths.push(slot.asset_path.clone());
                    continue;
                }

                let is_empty_default =
                    load_path.contains("CI_Neck_DEFAULT") || load_path.contains("CI_Head_DEFAULT");
                if !is_empty_default {
                    non_default_expected = non_default_expected.saturating_add(1);
                }

                // Verified live signature:
                // `SetSelfSlotClothingItem(Section: u8@0, SlotConfig: S_ClothingSlot(56B)@8, Reason: FString@64)`.
                let mut slot_set = false;
                if let Some(set_fn) = ue_ui::find_fn_on_obj(g, cm, "SetSelfSlotClothingItem") {
                    let offsets = if let Some(pool) = global_name_pool(g) {
                        find_property(&(*set_fn).base, pool, "SlotConfig")
                            .map(|sp| resolve_s_clothing_slot_offsets(g, sp))
                            .unwrap_or((0, 8, 24, 40))
                    } else {
                        (0, 8, 24, 40)
                    };
                    let slot_bytes =
                        pack_s_clothing_slot_bytes(asset as usize, &slot.colors, offsets);
                    let mut p = ue_ui::DynParams::new();
                    let w_sec = p.write_prop::<u8>(g, set_fn, "Section", section);
                    let w_cfg = p.write_prop::<[u8; 56]>(g, set_fn, "SlotConfig", slot_bytes);
                    let reason_guard = UeFString::from_str(FMemory::from_globals(g), "CoopSync").ok();
                    if let Some(ref rs) = reason_guard {
                        let _ = p.write_prop(g, set_fn, "Reason", *rs.as_raw());
                    }
                    if w_sec && w_cfg && p.call(g, cm, set_fn).is_ok() {
                        slot_set = true;
                        report.slots_applied = report.slots_applied.saturating_add(1);
                    } else {
                        logger::warn(
                            "OUTFIT_SYNC",
                            &format!(
                                "SetSelfSlotClothingItem param/call failed sec={section} w_sec={w_sec} w_cfg={w_cfg} path={load_path}"
                            ),
                        );
                    }
                    drop(reason_guard);
                }

                if !slot_set {
                    continue;
                }

                if let Some(mesh) = section_mesh_component(g, cm, section) {
                    ensure_clothing_mesh_visible(g, mesh);
                    if mesh_component_has_asset(g, mesh) {
                        report.meshes_bound = report.meshes_bound.saturating_add(1);
                        if !is_empty_default {
                            non_default_bound = non_default_bound.saturating_add(1);
                        }
                    }
                }

                // Locate or create the section's dynamic material instance.
                let section_mid = find_or_create_section_mid(g, cm, section, asset);

                // First run native `ChangeSectionColor` with its verified live signature:
                // `ChangeSectionColor(ColorSlot: i32@0, ColorSelection: i32@4, Section: u8@8, Material: UMaterialInstanceDynamic*@16)`.
                if let Some(cf) = ue_ui::find_fn_on_obj(g, cm, "ChangeSectionColor") {
                    for (color_idx, rgb) in slot.colors.iter().enumerate() {
                        let pal_idx = find_nearest_palette_index(&palette, *rgb);
                        let mut p = ue_ui::DynParams::new();
                        let w1 = p.write_prop::<i32>(g, cf, "ColorSlot", color_idx as i32);
                        let w2 = p.write_prop::<i32>(g, cf, "ColorSelection", pal_idx);
                        let w3 = p.write_prop::<u8>(g, cf, "Section", section);
                        let _ = p.write_prop::<*mut UObject>(
                            g,
                            cf,
                            "Material",
                            section_mid.unwrap_or(core::ptr::null_mut()),
                        );
                        if w1 && w2 && w3 && p.call(g, cm, cf).is_ok() {
                            report.colors_applied = report.colors_applied.saturating_add(1);
                        }
                    }
                }

                // Then push the EXACT arbitrary custom RGB values directly onto the live MIDs
                // (both `SectionToDynamicMaterialMap` MID and `Mesh_{Body,Neck,Head}` material slot MIDs).
                report.mid_color_overrides = report
                    .mid_color_overrides
                    .saturating_add(apply_mid_custom_colors_for_section(
                        g,
                        cm,
                        section,
                        section_mid,
                        &slot.colors,
                    ));
            }
        }
    }

    report.ok = report.rejected_paths.is_empty()
        && (report.slots_applied > 0 || report.slots_cleared > 0)
        && (non_default_expected == 0 || non_default_bound >= non_default_expected);
}

/// Apply exact `CustomColor1..3` / `Color1..3` vector overrides onto the section's MID(s).
unsafe fn apply_mid_custom_colors_for_section(
    g: &EngineGlobals,
    cm: *mut UObject,
    section: u8,
    section_mid: Option<*mut UObject>,
    colors: &[[f32; 3]; 3],
) -> u8 {
    let mut mids: Vec<*mut UObject> = Vec::new();
    if let Some(m) = section_mid {
        mids.push(m);
    }

    if let Some(mesh) = section_mesh_component(g, cm, section) {
        let num_mats = ue_ui::find_fn_on_obj(g, mesh, "GetNumMaterials")
            .and_then(|f| {
                let mut p = ue_ui::DynParams::new();
                p.call(g, mesh, f).ok()?;
                p.read_prop::<i32>(g, f, "ReturnValue")
            })
            .unwrap_or(1)
            .clamp(1, 4);
        let get_mat_fn = ue_ui::find_fn_on_obj(g, mesh, "GetMaterial");
        let create_mid_fn = ue_ui::find_fn_on_obj(g, mesh, "CreateDynamicMaterialInstance");
        for elem_idx in 0..num_mats {
            let cur_mat = get_mat_fn.and_then(|gm| {
                let mut gp = ue_ui::DynParams::new();
                let _ = gp.write_prop(g, gm, "ElementIndex", elem_idx);
                gp.call(g, mesh, gm).ok()?;
                let m = gp.read_prop::<*mut UObject>(g, gm, "ReturnValue")?;
                (!m.is_null() && is_readable_range(m as usize, size_of::<UObject>())).then_some(m)
            });
            let Some(mat) = cur_mat else { continue };
            let resolved_mid = if ue_ui::find_fn_on_obj(g, mat, "SetVectorParameterValue").is_some() {
                mat
            } else if let Some(cmid) = create_mid_fn {
                let mut cp = ue_ui::DynParams::new();
                let _ = cp.write_prop(g, cmid, "ElementIndex", elem_idx);
                let _ = write_obj_any(&mut cp, g, cmid, &["SourceMaterial", "Parent"], mat);
                if cp.call(g, mesh, cmid).is_ok() {
                    cp.read_prop::<*mut UObject>(g, cmid, "ReturnValue")
                        .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
                        .unwrap_or(mat)
                } else {
                    mat
                }
            } else {
                mat
            };
            if !mids.contains(&resolved_mid) {
                mids.push(resolved_mid);
            }
        }
    }

    const SLOT_PARAM_CANDIDATES: [&[&str]; 3] = [
        &["CustomColor1", "Color1", "Color_1", "Color 1", "PrimaryColor", "BaseColor1"],
        &["CustomColor2", "Color2", "Color_2", "Color 2", "SecondaryColor", "BaseColor2"],
        &["CustomColor3", "Color3", "Color_3", "Color 3", "TertiaryColor", "BaseColor3"],
    ];

    let mut applied = 0u8;
    for mat in mids {
        let Some(set_vec_fn) = ue_ui::find_fn_on_obj(g, mat, "SetVectorParameterValue") else {
            continue;
        };
        let mut any_on_mid = false;
        for (idx, candidates) in SLOT_PARAM_CANDIDATES.iter().enumerate() {
            let clean = sanitize_rgb(colors[idx]);
            let lin = FLinearColor {
                r: clean[0],
                g: clean[1],
                b: clean[2],
                a: 1.0,
            };
            for &param_str in *candidates {
                let Ok(fname) = lutt_ue5::fname_from_str(g, param_str, lutt_ue5::EFindName::Add) else {
                    continue;
                };
                let mut vp = ue_ui::DynParams::new();
                let w1 = vp.write_prop::<FName>(g, set_vec_fn, "ParameterName", fname);
                let w2 = vp.write_prop::<FLinearColor>(g, set_vec_fn, "Value", lin);
                if w1 && w2 && vp.call(g, mat, set_vec_fn).is_ok() {
                    any_on_mid = true;
                }
            }
        }
        if any_on_mid {
            applied = applied.saturating_add(3);
        }
    }
    applied
}

unsafe fn write_u8_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: u8,
) -> bool {
    for name in names {
        if p.write_prop::<u8>(g, func, name, val) {
            return true;
        }
    }
    false
}

unsafe fn write_i32_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: i32,
) -> bool {
    for name in names {
        if p.write_prop::<i32>(g, func, name, val) {
            return true;
        }
    }
    false
}

unsafe fn write_obj_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: *mut UObject,
) -> bool {
    for name in names {
        if p.write_prop::<*mut UObject>(g, func, name, val) {
            return true;
        }
    }
    false
}

unsafe fn read_obj_any(
    p: &ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
) -> Option<*mut UObject> {
    for name in names {
        if let Some(v) = p.read_prop::<*mut UObject>(g, func, name) {
            return Some(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn catalog_contains_all_36_items_and_all_11_ci_and_2_pda_cl_items() {
        assert_eq!(ALL_CLOTHING_ASSETS.len(), 36);

        let mut seen = HashSet::new();
        let mut body = 0usize;
        let mut neck = 0usize;
        let mut head = 0usize;
        let mut ci_count = 0usize;
        let mut pda_cl_count = 0usize;

        for &(path, sec) in ALL_CLOTHING_ASSETS {
            assert!(seen.insert(path), "duplicate clothing asset path: {path}");
            assert!(
                is_valid_clothing_asset_path(path),
                "protocol validator rejected catalog path: {path}"
            );
            assert_eq!(clothing_section_for_asset(path), Some(sec));
            match sec {
                SECTION_BODY => body += 1,
                SECTION_NECK => neck += 1,
                SECTION_HEAD => head += 1,
                other => panic!("unexpected section {other}"),
            }
            let leaf = path.rsplit('/').next().unwrap_or(path);
            if leaf.starts_with("CI_") {
                ci_count += 1;
            } else if leaf.starts_with("PDA_CL_") {
                pda_cl_count += 1;
            }
        }

        assert_eq!(body, 11);
        assert_eq!(neck, 11);
        assert_eq!(head, 14);
        assert_eq!(ci_count, 11);
        assert_eq!(pda_cl_count, 2);

        // Explicitly confirm key CI_* and PDA_CL_* items (ElfSuit, SantaSuit) are present.
        for required_item in [
            "CI_Body_DEFAULT",
            "CI_Body_Sweater_Flowers1",
            "CI_Body_Sweater_Flowers2",
            "CI_Body_Sweater_Striped",
            "CI_Body_Sweater_Christmas",
            "CI_Neck_DEFAULT",
            "CI_Neck_Scarf01",
            "CI_Neck_Scarf02",
            "CI_Head_DEFAULT",
            "CI_Head_MotorcycleHelmet",
            "CI_Head_SkiMask1",
            "PDA_CL_ElfSuit",
            "PDA_CL_SantaSuit",
        ] {
            assert!(
                is_known_clothing_asset(required_item),
                "missing required clothing item {required_item}"
            );
        }
        let elf = sanitize_outfit_slot(
            SECTION_BODY,
            OutfitSlot {
                asset_path: "PDA_CL_ElfSuit".to_string(),
                colors: DEFAULT_SLOT_COLORS,
            },
        )
        .expect("PDA_CL_ElfSuit should canonicalize");
        assert_eq!(
            elf.asset_path,
            "/Game/Blueprints/Clothing/ClothingItems/Body/ElfSuit/PDA_CL_ElfSuit.PDA_CL_ElfSuit"
        );
        let santa = sanitize_outfit_slot(
            SECTION_BODY,
            OutfitSlot {
                asset_path: "PDA_CL_SantaSuit".to_string(),
                colors: DEFAULT_SLOT_COLORS,
            },
        )
        .expect("PDA_CL_SantaSuit should canonicalize");
        assert_eq!(
            santa.asset_path,
            "/Game/Blueprints/Clothing/ClothingItems/Body/SantaSuit/PDA_CL_SantaSuit.PDA_CL_SantaSuit"
        );
    }

    #[test]
    fn sanitize_and_palette_resolution_handle_edge_cases() {
        let valid = sanitize_outfit_slot(
            SECTION_HEAD,
            OutfitSlot {
                asset_path: "CI_Head_MotorcycleHelmet".to_string(),
                colors: [[1.5, -0.2, f32::NAN], [0.2, 0.4, 0.6], [0.0, 1.0, 0.5]],
            },
        )
        .expect("CI_Head_MotorcycleHelmet should canonicalize");
        assert_eq!(
            valid.asset_path,
            "/Game/Blueprints/Clothing/ClothingItems/Head/MotorcycleHelmet/CI_Head_MotorcycleHelmet.CI_Head_MotorcycleHelmet"
        );
        assert_eq!(valid.colors[0], [1.0, 0.0, 1.0]);
        assert_eq!(valid.colors[1], [0.2, 0.4, 0.6]);

        // Wrong section rejected
        assert!(sanitize_outfit_slot(
            SECTION_BODY,
            OutfitSlot {
                asset_path: "CI_Head_MotorcycleHelmet".to_string(),
                colors: DEFAULT_SLOT_COLORS,
            }
        )
        .is_err());

        // Path traversal rejected
        assert!(sanitize_outfit_slot(
            SECTION_BODY,
            OutfitSlot {
                asset_path: "/Game/Blueprints/Clothing/ClothingItems/Body/../../Evil".to_string(),
                colors: DEFAULT_SLOT_COLORS,
            }
        )
        .is_err());

        // Palette lookup + fallback
        let custom_palette = vec![[0.1, 0.2, 0.3], [0.9, 0.8, 0.7]];
        assert_eq!(
            resolve_palette_color(&custom_palette, 1, [0.5, 0.5, 0.5]),
            [0.9, 0.8, 0.7]
        );
        assert_eq!(
            resolve_palette_color(&custom_palette, -1, [0.25, 0.5, 0.75]),
            [0.25, 0.5, 0.75]
        );
        assert_eq!(
            resolve_palette_color(&custom_palette, 999, [0.3, 0.4, 0.5]),
            [0.3, 0.4, 0.5]
        );
    }

    #[test]
    fn manager_override_broadcast_connect_and_remote_queue_lifecycle() {
        let mut mgr = OutfitSyncManager::default();
        let mut out = Vec::new();
        assert!(mgr.peer_outfit(0).is_none());

        mgr.set_session(true, 0);
        mgr.set_local_outfit_override(
            None,
            SECTION_BODY,
            Some(OutfitSlot {
                asset_path: "CI_Body_Sweater_Flowers1".to_string(),
                colors: [[0.8, 0.1, 0.2], [0.1, 0.6, 0.2], [0.9, 0.9, 0.8]],
            }),
            &mut out,
        )
        .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, None);
        match &out[0].1 {
            NetMessage::PlayerOutfit { peer_id, slots } => {
                assert_eq!(*peer_id, 0);
                assert!(slots[0]
                    .as_ref()
                    .unwrap()
                    .asset_path
                    .ends_with("CI_Body_Sweater_Flowers1"));
                assert!(slots[1].is_none());
                assert!(slots[2].is_none());
            }
            other => panic!("expected PlayerOutfit, got {other:?}"),
        }

        // Unicast sync to newly connected peer
        out.clear();
        mgr.on_peer_connected(2, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, Some(2));

        // Remote peer outfit sanitized & queued for proxy apply
        let accepted = mgr.on_remote_outfit(
            2,
            [
                Some(OutfitSlot {
                    asset_path: "/Game/Blueprints/Clothing/ClothingItems/Body/ChristmasTree/CL_Body_ChristmasTreeSuit.CL_Body_ChristmasTreeSuit".to_string(),
                    colors: DEFAULT_SLOT_COLORS,
                }),
                Some(OutfitSlot {
                    asset_path: "/Game/Blueprints/Clothing/ClothingItems/Neck/Scarf02/CI_Neck_Scarf02.CI_Neck_Scarf02".to_string(),
                    colors: [[0.2, 0.4, 0.8], [1.0, 1.0, 1.0], [0.5, 0.5, 0.5]],
                }),
                Some(OutfitSlot {
                    asset_path: "/Game/Evil/NotClothing".to_string(),
                    colors: DEFAULT_SLOT_COLORS,
                }),
            ],
        );
        assert!(accepted);
        let peer2 = mgr.peer_outfit(2).expect("peer 2 outfit cached");
        assert!(peer2[0].is_some());
        assert!(peer2[1].is_some());
        assert!(peer2[2].is_none(), "invalid head path must be dropped");

        let pending = mgr.take_pending_proxy_outfit(2).expect("pending apply queued");
        assert!(pending[1].is_some());
        assert!(mgr.take_pending_proxy_outfit(2).is_none());

        let snap = mgr.snapshot();
        assert_eq!(snap.catalog_total_items, 36);
        assert_eq!(snap.catalog_ci_items, 11);
        assert_eq!(snap.remote_peer_count, 1);

        mgr.on_peer_disconnected(2);
        assert!(mgr.peer_outfit(2).is_none());

        // Self-echo ignored
        assert!(!mgr.on_remote_outfit(0, [None, None, None]));

        mgr.reset();
        assert!(!mgr.snapshot().in_session);
    }

    #[test]
    fn apply_outfit_null_actor_is_safe_noop() {
        let g = EngineGlobals::default();
        let report = OutfitSyncManager::apply_outfit_to_proxy_actor(
            &g,
            core::ptr::null_mut(),
            &[None, None, None],
        );
        assert!(!report.ok);
        assert_eq!(report.slots_applied, 0);
    }

    #[test]
    fn s_clothing_slot_packing_and_nearest_palette_index_match_ue5_layout() {
        let fake_ptr = 0x1234_5678_9ABC_DEF0usize;
        let colors = [[0.9, 0.1, 0.2], [0.1, 0.8, 0.3], [0.2, 0.4, 0.95]];
        let packed = pack_s_clothing_slot_bytes(fake_ptr, &colors, (0, 8, 24, 40));
        assert_eq!(packed.len(), 56);
        let ptr_out = u64::from_ne_bytes(packed[0..8].try_into().unwrap()) as usize;
        assert_eq!(ptr_out, fake_ptr);
        let c1_r = f32::from_ne_bytes(packed[8..12].try_into().unwrap());
        let c1_a = f32::from_ne_bytes(packed[20..24].try_into().unwrap());
        let c3_b = f32::from_ne_bytes(packed[48..52].try_into().unwrap());
        assert!((c1_r - 0.9).abs() < 1e-6);
        assert!((c1_a - 1.0).abs() < 1e-6);
        assert!((c3_b - 0.95).abs() < 1e-6);

        // Nearest palette index finds festive red (0), pine green (1), winter blue (2)
        assert_eq!(find_nearest_palette_index(&[], [0.9, 0.1, 0.1]), 0);
        assert_eq!(find_nearest_palette_index(&[], [0.1, 0.5, 0.2]), 1);
        assert_eq!(find_nearest_palette_index(&[], [0.1, 0.3, 0.8]), 2);

        let def = default_starter_outfit();
        assert!(def[0].as_ref().unwrap().asset_path.ends_with("CI_Body_DEFAULT"));
    }
}
