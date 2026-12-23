//! Host/Moderator synced Time of Day control via native UE5 `Lighting_*` streaming sublevels.
//!
//! Swaps ONLY verified lighting scenario sublevels (`Lighting_*`, `LightingScenario_*`,
//! `LightingTrainFoggy`) inside `00_MasterLevel1` using `ULevelStreaming` (`LevelStreamingDynamic`)
//! and syncs `BP_LevelStreamingManager_C::UpdateLoadedLevels()`. Town geometry and
//! `BP_DecorationManager` / `BP_Decoration_*` actors are NEVER unloaded or mutated.

use std::collections::HashMap;

use lutt_protocol::messages::TimeOfDayPreset;
use lutt_ue5::{
    fname_from_str, global_name_pool, is_readable_range, resolve_property_offset,
    with_mod_call_guard, EFindName, EngineGlobals, FName, TArray, UObject,
};
use serde::Serialize;

use crate::logger;
use crate::sync::streaming::is_playable_zone;
use crate::ui::registry::ue_ui;

const SWAP_TIMEOUT_SECS: f32 = 6.0;
const IDLE_RESCAN_SECS: f32 = 1.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveLightingEntry {
    pub name: String,
    pub is_loaded: bool,
    pub is_visible: bool,
    pub should_be_loaded: bool,
    pub is_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LightingSwapCommand {
    Noop,
    WaitPending,
    Unload(Vec<String>),
    Load(String),
    FinishSyncLoadedLevels(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwapPhase {
    Idle,
    Unloading,
    Loading,
}

impl SwapPhase {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Unloading => "unloading",
            Self::Loading => "loading",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TimeOfDaySyncSnapshot {
    pub desired_preset: TimeOfDayPreset,
    pub active_zone: String,
    pub zone_default_lighting: Option<String>,
    pub target_lighting_level: Option<String>,
    pub active_lighting_level: Option<String>,
    pub loaded_lighting_levels: Vec<String>,
    pub loaded_lighting_count: usize,
    pub discovered_lighting_count: usize,
    pub swap_phase: &'static str,
    pub swaps_started: u64,
    pub swaps_completed: u64,
    pub swaps_timed_out: u64,
    pub used_cross_zone_fallback: bool,
}

/// Extracts the short sublevel name (e.g. `"Lighting_PublicNIght"`) from a UE package/object path.
pub fn short_sublevel_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    let tail = trimmed.rsplit('/').next().unwrap_or(trimmed);
    tail.split('.').next().unwrap_or(tail)
}

/// Returns `true` strictly for UE5 lighting sublevels (`Lighting_*`, `LightingScenario_*`,
/// `LightingTrain*`). Guaranteed `false` for all town geometry, master, menu, and decoration maps.
pub fn is_lighting_sublevel_name(raw: &str) -> bool {
    let short = short_sublevel_name(raw);
    if short.is_empty() {
        return false;
    }
    let lower = short.to_ascii_lowercase();
    lower.starts_with("lighting_")
        || lower.starts_with("lightingscenario_")
        || lower.starts_with("lightingtrain")
}

/// Ordered lighting sublevel prefixes for each canonical campaign neighborhood.
pub fn lighting_prefixes_for_zone(zone_id: &str) -> &'static [&'static str] {
    match zone_id {
        "Apartment" => &["Lighting_Apartment"],
        "Downtown" => &["Lighting_Downtown"],
        "HospitalRadio" => &["Lighting_Hospital"],
        "LibraryPostOffice" => &["Lighting_Library"],
        "Market" | "Market02" | "MarketPOSTGAME" => &["Lighting_Market"],
        "Tower" => &["Lighting_MarketAndTower", "Lighting_Market"],
        "Midtown" => &["Lighting_Midtown"],
        "Park01" => &["Lighting_Park01", "Lighting_Park"],
        "Park02" => &["Lighting_Park"],
        "Park03" => &["Lighting_Park03", "Lighting_Park"],
        "Public" => &["Lighting_Public"],
        "School" => &["Lighting_School"],
        "Suburb01" => &["Lighting_Suburb01"],
        "Suburb02" => &["Lighting_Suburb02"],
        "Suburb03" => &["Lighting_Suburb03"],
        "Suburb04" => &["Lighting_Suburb04"],
        "Suburb05" => &["Lighting_Suburb05"],
        "Suburb06" => &["Lighting_Suburb06"],
        "TrainStation" => &["Lighting_TrainStation", "LightingTrain"],
        "TutHome" => &["LightingScenario_TutHome_"],
        "Windmill01" => &["LightingScenario_Windmill01_"],
        _ => &[],
    }
}

fn find_available_ci(available: &[String], candidate: &str) -> Option<String> {
    let cand = short_sublevel_name(candidate);
    available
        .iter()
        .find(|a| short_sublevel_name(a).eq_ignore_ascii_case(cand))
        .map(|a| short_sublevel_name(a).to_string())
}

fn matches_zone_prefix(zone_id: &str, level_name: &str) -> bool {
    let lower = short_sublevel_name(level_name).to_ascii_lowercase();
    lighting_prefixes_for_zone(zone_id)
        .iter()
        .any(|p| lower.starts_with(&p.to_ascii_lowercase()))
}

/// Dynamically resolves the exact live UE lighting sublevel name for `(zone_id, preset)`.
/// Returns `(exact_case_name, used_cross_zone_fallback)`.
pub fn resolve_target_lighting_level(
    zone_id: &str,
    preset: TimeOfDayPreset,
    native_default: Option<&str>,
    available: &[String],
) -> Option<(String, bool)> {
    if preset == TimeOfDayPreset::Auto {
        let def = native_default?;
        if let Some(exact) = find_available_ci(available, def) {
            return Some((exact, false));
        }
        let s = short_sublevel_name(def);
        return (!s.is_empty()).then(|| (s.to_string(), false));
    }

    let suffixes: &[&str] = match preset {
        TimeOfDayPreset::Auto => unreachable!(),
        TimeOfDayPreset::Day => &["Day", "Morning"],
        TimeOfDayPreset::Evening => &["Evening", "Dusk"],
        TimeOfDayPreset::Night => &["Night"],
        TimeOfDayPreset::Snowy => &["Snowy", "Foggy"],
    };

    for prefix in lighting_prefixes_for_zone(zone_id) {
        for suffix in suffixes {
            let cand = format!("{prefix}{suffix}");
            if let Some(exact) = find_available_ci(available, &cand) {
                return Some((exact, false));
            }
        }
    }

    // Universal cross-zone lighting fallback for zones missing a preset (e.g. School Day,
    // Suburb01 Snowy, Suburb03/05 Day). Lighting_* sublevels hold only sky/sun/fog/skylight.
    let universal: &[&str] = match preset {
        TimeOfDayPreset::Auto => &[],
        TimeOfDayPreset::Day => &[
            "Lighting_Suburb01Day",
            "Lighting_DowntownDay",
            "Lighting_ParkDay",
            "Lighting_PublicDay",
        ],
        TimeOfDayPreset::Evening => &[
            "Lighting_Suburb01Evening",
            "Lighting_SchoolEvening",
            "Lighting_DowntownEvening",
        ],
        TimeOfDayPreset::Night => &[
            "Lighting_SchoolNight",
            "Lighting_Suburb01Night",
            "Lighting_DowntownNight",
        ],
        TimeOfDayPreset::Snowy => &[
            "Lighting_SchoolSnowy",
            "Lighting_DowntownSnowy",
            "Lighting_ParkSnowy",
            "Lighting_Park03Snowy",
        ],
    };
    for cand in universal {
        if let Some(exact) = find_available_ci(available, cand) {
            return Some((exact, true));
        }
    }

    native_default.and_then(|def| {
        find_available_ci(available, def).map(|exact| (exact, false)).or_else(|| {
            let s = short_sublevel_name(def);
            (!s.is_empty()).then(|| (s.to_string(), false))
        })
    })
}

pub struct TimeOfDaySyncManager {
    desired_preset: TimeOfDayPreset,
    active_zone: String,
    zone_defaults: HashMap<String, String>,
    discovered_levels: Vec<String>,
    target_lighting_level: Option<String>,
    active_lighting_level: Option<String>,
    loaded_lighting_levels: Vec<String>,
    last_applied_zone: String,
    last_applied_level: Option<String>,
    phase: SwapPhase,
    phase_elapsed_secs: f32,
    pending_sync_loaded_levels: bool,
    needs_reconcile: bool,
    restore_auto_after_leave: bool,
    rescan_cooldown_secs: f32,
    used_cross_zone_fallback: bool,
    swaps_started: u64,
    swaps_completed: u64,
    swaps_timed_out: u64,
}

impl Default for TimeOfDaySyncManager {
    fn default() -> Self {
        Self {
            desired_preset: TimeOfDayPreset::Auto,
            active_zone: String::new(),
            zone_defaults: HashMap::new(),
            discovered_levels: Vec::new(),
            target_lighting_level: None,
            active_lighting_level: None,
            loaded_lighting_levels: Vec::new(),
            last_applied_zone: String::new(),
            last_applied_level: None,
            phase: SwapPhase::Idle,
            phase_elapsed_secs: 0.0,
            pending_sync_loaded_levels: false,
            needs_reconcile: false,
            restore_auto_after_leave: false,
            rescan_cooldown_secs: 0.0,
            used_cross_zone_fallback: false,
            swaps_started: 0,
            swaps_completed: 0,
            swaps_timed_out: 0,
        }
    }
}

impl TimeOfDaySyncManager {
    #[inline]
    pub fn desired_preset(&self) -> TimeOfDayPreset {
        self.desired_preset
    }

    pub fn set_desired_preset(&mut self, preset: TimeOfDayPreset) {
        if self.desired_preset != preset {
            self.desired_preset = preset;
            self.needs_reconcile = true;
            self.rescan_cooldown_secs = 0.0;
        }
    }

    /// Resets desired Time of Day to `Auto` on leaving a co-op session and schedules a clean
    /// restore of the current playable zone's native default lighting if an override was active.
    pub fn on_leave_session(&mut self) {
        let had_override = self.desired_preset != TimeOfDayPreset::Auto
            || self.loaded_lighting_levels.len() > 1
            || self
                .active_lighting_level
                .as_deref()
                .zip(self.zone_defaults.get(&self.active_zone).map(String::as_str))
                .is_some_and(|(cur, def)| !cur.eq_ignore_ascii_case(def));
        self.desired_preset = TimeOfDayPreset::Auto;
        self.restore_auto_after_leave = had_override;
        self.needs_reconcile = had_override;
        self.rescan_cooldown_secs = 0.0;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn snapshot(&self) -> TimeOfDaySyncSnapshot {
        TimeOfDaySyncSnapshot {
            desired_preset: self.desired_preset,
            active_zone: self.active_zone.clone(),
            zone_default_lighting: self.zone_defaults.get(&self.active_zone).cloned(),
            target_lighting_level: self.target_lighting_level.clone(),
            active_lighting_level: self.active_lighting_level.clone(),
            loaded_lighting_levels: self.loaded_lighting_levels.clone(),
            loaded_lighting_count: self.loaded_lighting_levels.len(),
            discovered_lighting_count: self.discovered_levels.len(),
            swap_phase: self.phase.as_str(),
            swaps_started: self.swaps_started,
            swaps_completed: self.swaps_completed,
            swaps_timed_out: self.swaps_timed_out,
            used_cross_zone_fallback: self.used_cross_zone_fallback,
        }
    }

    /// Pure deterministic step of the serialized lighting swapper (unit-tested offline & driven
    /// live on the UE game thread). Guarantees `Unload -> WaitPending -> Load -> WaitPending` so
    /// two lighting sublevels are NEVER stacked even under rapid preset spam.
    pub fn step_state_machine(
        &mut self,
        zone_id: &str,
        entries: &[LiveLightingEntry],
        dt: f32,
    ) -> LightingSwapCommand {
        if !is_playable_zone(zone_id) {
            self.phase = SwapPhase::Idle;
            self.phase_elapsed_secs = 0.0;
            self.pending_sync_loaded_levels = false;
            return LightingSwapCommand::Noop;
        }

        if self.active_zone != zone_id {
            self.active_zone = zone_id.to_string();
            self.phase = SwapPhase::Idle;
            self.phase_elapsed_secs = 0.0;
            self.pending_sync_loaded_levels = false;
            self.needs_reconcile = true;
        }

        let mut avail = Vec::with_capacity(entries.len());
        let mut loaded = Vec::new();
        let mut any_pending = false;
        for e in entries {
            if !is_lighting_sublevel_name(&e.name) {
                continue;
            }
            avail.push(e.name.clone());
            if e.is_loaded || e.is_visible || e.should_be_loaded {
                loaded.push(e.name.clone());
            }
            if e.is_pending {
                any_pending = true;
            }
        }
        self.discovered_levels = avail;
        self.loaded_lighting_levels = loaded.clone();

        // Capture native default lighting on first settled observation in this zone, ignoring
        // any stale override carried over from a previous zone.
        if !self.zone_defaults.contains_key(zone_id) && !loaded.is_empty() {
            let prev_override = if !self.last_applied_zone.is_empty()
                && self.last_applied_zone != zone_id
            {
                self.last_applied_level.as_deref()
            } else {
                None
            };
            let native = loaded
                .iter()
                .find(|n| {
                    matches_zone_prefix(zone_id, n)
                        && prev_override.is_none_or(|p| !p.eq_ignore_ascii_case(n))
                })
                .or_else(|| {
                    loaded
                        .iter()
                        .find(|n| prev_override.is_none_or(|p| !p.eq_ignore_ascii_case(n)))
                })
                .or_else(|| loaded.first())
                .cloned();
            if let Some(def) = native {
                self.zone_defaults.insert(zone_id.to_string(), def);
            }
        }

        let native_def = self.zone_defaults.get(zone_id).map(String::as_str);
        let Some((target, used_fallback)) = resolve_target_lighting_level(
            zone_id,
            self.desired_preset,
            native_def,
            &self.discovered_levels,
        ) else {
            self.target_lighting_level = None;
            self.used_cross_zone_fallback = false;
            self.active_lighting_level = loaded.first().cloned();
            self.phase = SwapPhase::Idle;
            self.needs_reconcile = false;
            return LightingSwapCommand::Noop;
        };

        self.target_lighting_level = Some(target.clone());
        self.used_cross_zone_fallback = used_fallback;

        let target_entry = entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(&target));
        let target_ready = target_entry
            .is_some_and(|e| e.is_loaded && e.is_visible && e.should_be_loaded && !e.is_pending);
        let extras: Vec<String> = entries
            .iter()
            .filter(|e| {
                is_lighting_sublevel_name(&e.name)
                    && !e.name.eq_ignore_ascii_case(&target)
                    && (e.is_loaded || e.is_visible || e.should_be_loaded)
            })
            .map(|e| e.name.clone())
            .collect();

        // Wait while any lighting sublevel has an in-flight UE streaming transition.
        if any_pending {
            self.phase_elapsed_secs += dt.max(0.0);
            if self.phase_elapsed_secs < SWAP_TIMEOUT_SECS {
                return LightingSwapCommand::WaitPending;
            }
            self.swaps_timed_out = self.swaps_timed_out.saturating_add(1);
            self.phase = SwapPhase::Idle;
            self.phase_elapsed_secs = 0.0;
        }

        // Converged: strictly 1 lighting sublevel loaded and visible, matching `target`.
        if extras.is_empty() && target_ready {
            let finishing = self.pending_sync_loaded_levels || self.phase != SwapPhase::Idle;
            self.phase = SwapPhase::Idle;
            self.phase_elapsed_secs = 0.0;
            self.active_lighting_level = Some(target.clone());
            self.last_applied_zone = zone_id.to_string();
            self.last_applied_level = Some(target.clone());
            self.needs_reconcile = false;
            if self.desired_preset == TimeOfDayPreset::Auto {
                self.restore_auto_after_leave = false;
            }
            if finishing {
                self.pending_sync_loaded_levels = false;
                self.swaps_completed = self.swaps_completed.saturating_add(1);
                return LightingSwapCommand::FinishSyncLoadedLevels(target);
            }
            return LightingSwapCommand::Noop;
        }

        // Step 1: Unload any non-target lighting sublevels before loading `target`.
        if !extras.is_empty() {
            if self.phase == SwapPhase::Unloading {
                self.phase_elapsed_secs += dt.max(0.0);
                let any_still_wanted = entries.iter().any(|e| {
                    extras.iter().any(|x| x.eq_ignore_ascii_case(&e.name)) && e.should_be_loaded
                });
                if !any_still_wanted && self.phase_elapsed_secs < SWAP_TIMEOUT_SECS {
                    return LightingSwapCommand::WaitPending;
                }
                if self.phase_elapsed_secs >= SWAP_TIMEOUT_SECS {
                    self.swaps_timed_out = self.swaps_timed_out.saturating_add(1);
                    self.phase_elapsed_secs = 0.0;
                }
            }
            if !self.pending_sync_loaded_levels {
                self.swaps_started = self.swaps_started.saturating_add(1);
                self.pending_sync_loaded_levels = true;
            }
            self.phase = SwapPhase::Unloading;
            self.phase_elapsed_secs = 0.0;
            return LightingSwapCommand::Unload(extras);
        }

        // Step 2: No extra lighting sublevels remain; now load `target`.
        if self.phase == SwapPhase::Loading {
            self.phase_elapsed_secs += dt.max(0.0);
            if target_entry.is_some_and(|e| e.should_be_loaded)
                && self.phase_elapsed_secs < SWAP_TIMEOUT_SECS
            {
                return LightingSwapCommand::WaitPending;
            }
            if self.phase_elapsed_secs >= SWAP_TIMEOUT_SECS {
                self.swaps_timed_out = self.swaps_timed_out.saturating_add(1);
                self.phase_elapsed_secs = 0.0;
            }
        }
        if !self.pending_sync_loaded_levels {
            self.swaps_started = self.swaps_started.saturating_add(1);
            self.pending_sync_loaded_levels = true;
        }
        self.phase = SwapPhase::Loading;
        self.phase_elapsed_secs = 0.0;
        LightingSwapCommand::Load(target)
    }

    /// Game-thread tick driving live UE5 lighting sublevel reconciliation.
    pub fn tick(
        &mut self,
        g: Option<&EngineGlobals>,
        dt: f32,
        zone_id: &str,
        zone_settled: bool,
        in_session: bool,
    ) {
        if !in_session && !self.restore_auto_after_leave {
            return;
        }
        if !zone_settled || !is_playable_zone(zone_id) {
            if self.phase != SwapPhase::Idle {
                self.phase = SwapPhase::Idle;
                self.phase_elapsed_secs = 0.0;
                self.pending_sync_loaded_levels = false;
                self.needs_reconcile = true;
            }
            if !in_session && !is_playable_zone(zone_id) {
                self.restore_auto_after_leave = false;
            }
            return;
        }
        let Some(g) = g else { return };

        if self.active_zone != zone_id {
            self.needs_reconcile = true;
            self.rescan_cooldown_secs = 0.0;
        }

        self.rescan_cooldown_secs = (self.rescan_cooldown_secs - dt).max(0.0);
        let should_poll = self.needs_reconcile
            || self.phase != SwapPhase::Idle
            || self.restore_auto_after_leave
            || self.rescan_cooldown_secs <= 0.0;
        if !should_poll {
            return;
        }
        if self.phase == SwapPhase::Idle && !self.needs_reconcile {
            self.rescan_cooldown_secs = IDLE_RESCAN_SECS;
        }

        // Wait until `BP_LevelStreamingManager_C` is not actively executing a full zone load.
        if unsafe { !is_streaming_manager_queue_idle(g) } {
            return;
        }

        let live = unsafe { collect_live_lighting_entries_ue(g) };
        if live.is_empty() {
            return;
        }
        let entries: Vec<LiveLightingEntry> = live.iter().map(|(e, _)| e.clone()).collect();
        let cmd = self.step_state_machine(zone_id, &entries, dt);
        match cmd {
            LightingSwapCommand::Noop | LightingSwapCommand::WaitPending => {}
            LightingSwapCommand::Unload(names) => {
                for nm in &names {
                    if let Some((_, objs)) =
                        live.iter().find(|(e, _)| e.name.eq_ignore_ascii_case(nm))
                    {
                        for &obj in objs {
                            unsafe { set_level_streaming_active_ue(g, obj, false) };
                        }
                    }
                }
                logger::info(
                    "TIME_OF_DAY",
                    &format!(
                        "unload zone={zone_id} preset={:?} levels={:?}",
                        self.desired_preset, names
                    ),
                );
            }
            LightingSwapCommand::Load(target) => {
                if let Some((_, objs)) = live
                    .iter()
                    .find(|(e, _)| e.name.eq_ignore_ascii_case(&target))
                {
                    if let Some(&primary) = objs.first() {
                        for &dup in objs.iter().skip(1) {
                            unsafe { set_level_streaming_active_ue(g, dup, false) };
                        }
                        unsafe { set_level_streaming_active_ue(g, primary, true) };
                        if self.swaps_timed_out > 0 {
                            unsafe { load_stream_level_via_manager_ue(g, &target) };
                        }
                        logger::info(
                            "TIME_OF_DAY",
                            &format!(
                                "load zone={zone_id} preset={:?} target={target} fallback={} instances={}",
                                self.desired_preset,
                                self.used_cross_zone_fallback,
                                objs.len()
                            ),
                        );
                    }
                }
            }
            LightingSwapCommand::FinishSyncLoadedLevels(target) => {
                if self.used_cross_zone_fallback {
                    if let Some((_, objs)) = live
                        .iter()
                        .find(|(e, _)| e.name.eq_ignore_ascii_case(&target))
                    {
                        for &obj in objs {
                            unsafe { hide_cross_zone_lighting_meshes_ue(g, obj) };
                        }
                    }
                }
                unsafe { sync_streaming_manager_loaded_levels_ue(g) };
                logger::info(
                    "TIME_OF_DAY",
                    &format!(
                        "converged zone={zone_id} preset={:?} active={target} fallback={} loaded={:?}",
                        self.desired_preset, self.used_cross_zone_fallback, self.loaded_lighting_levels
                    ),
                );
            }
        }
    }
}

unsafe fn read_gworld_ptr(g: &EngineGlobals) -> *mut UObject {
    let slot = if g.gworld != 0 { g.gworld } else { g.gworld_alt };
    if slot != 0 && is_readable_range(slot, core::mem::size_of::<usize>()) {
        let ptr = *(slot as *const usize) as *mut UObject;
        if !ptr.is_null() && is_readable_range(ptr as usize, core::mem::size_of::<UObject>()) {
            return ptr;
        }
    }
    core::ptr::null_mut()
}

/// Reads `GWorld->StreamingLevels` directly in exact UE `0..N` order (matching
/// `UGameplayStatics::LoadStreamLevel`), falling back to `GUObjectArray` filtered by
/// `outer_private == GWorld` if needed.
unsafe fn enumerate_gworld_streaming_objects_ue(g: &EngineGlobals) -> (Vec<*mut UObject>, &'static str) {
    let gworld = read_gworld_ptr(g);
    if !gworld.is_null() && !(*gworld).class_private.is_null() {
        if let Some(pool) = global_name_pool(g) {
            if let Some(info) =
                resolve_property_offset(&(*(*gworld).class_private).base, pool, "StreamingLevels")
            {
                let addr = (gworld as usize).saturating_add(info.offset);
                if is_readable_range(addr, core::mem::size_of::<TArray<*mut UObject>>()) {
                    let arr = &*(addr as *const TArray<*mut UObject>);
                    let len = arr.len().min(512);
                    if len > 0
                        && !arr.data.is_null()
                        && is_readable_range(
                            arr.data as usize,
                            len * core::mem::size_of::<*mut UObject>(),
                        )
                    {
                        let mut out = Vec::with_capacity(len);
                        for i in 0..len {
                            let ptr = *arr.data.add(i);
                            if !ptr.is_null()
                                && is_readable_range(ptr as usize, core::mem::size_of::<UObject>())
                            {
                                out.push(ptr);
                            }
                        }
                        if !out.is_empty() {
                            return (out, "gworld_streaming_levels");
                        }
                    }
                }
            }
        }
    }
    let objs: Vec<*mut UObject> = ue_ui::find_live_objects_by_class(g, "LevelStreamingDynamic")
        .into_iter()
        .filter(|&o| gworld.is_null() || (*o).outer_private == gworld)
        .collect();
    (objs, "guobject_outer_gworld")
}

/// Aggregates `GWorld` lighting streaming entries by lowercase short name while preserving
/// exact `GWorld->StreamingLevels` primary order and retaining all duplicate pointers so
/// `Unload` turns off every duplicate instance (e.g. vanilla `Lighting_SchoolNight` x2).
pub fn aggregate_lighting_entries<T>(
    raw_items: Vec<(LiveLightingEntry, T)>,
) -> Vec<(LiveLightingEntry, Vec<T>)> {
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<(LiveLightingEntry, Vec<T>)> = Vec::new();
    for (entry, handle) in raw_items {
        let key = entry.name.to_ascii_lowercase();
        if let Some(&idx) = index_by_key.get(&key) {
            let (agg, handles) = &mut out[idx];
            agg.is_loaded |= entry.is_loaded;
            agg.is_visible |= entry.is_visible;
            agg.should_be_loaded |= entry.should_be_loaded;
            agg.is_pending |= entry.is_pending;
            handles.push(handle);
        } else {
            let idx = out.len();
            index_by_key.insert(key, idx);
            out.push((entry, vec![handle]));
        }
    }
    out
}

unsafe fn collect_live_lighting_entries_ue(
    g: &EngineGlobals,
) -> Vec<(LiveLightingEntry, Vec<*mut UObject>)> {
    let (objs, _) = enumerate_gworld_streaming_objects_ue(g);
    let mut raw_items = Vec::new();
    for obj in objs {
        let Some(raw) = read_streaming_package_name_ue(g, obj) else {
            continue;
        };
        let short = short_sublevel_name(&raw);
        if !is_lighting_sublevel_name(short) {
            continue;
        }
        if let Some(entry) = query_streaming_entry_ue(g, obj, short) {
            raw_items.push((entry, obj));
        }
    }
    aggregate_lighting_entries(raw_items)
}

unsafe fn load_stream_level_via_manager_ue(g: &EngineGlobals, level_name: &str) {
    let Ok(fnm) = fname_from_str(g, level_name, EFindName::Add) else {
        return;
    };
    with_mod_call_guard(|| {
        for mgr in ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C") {
            if let Some(f) = ue_ui::find_fn_on_obj(g, mgr, "LoadStreamLevelCustom") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_prop::<FName>(g, f, "LevelName", fnm);
                let _ = p.write_bool(g, f, "bMakeVisibleAfterLoad", true);
                let _ = p.write_bool(g, f, "bShouldBlockOnLoad", false);
                let _ = p.call(g, mgr, f);
            }
        }
    });
}

unsafe fn is_streaming_manager_queue_idle(g: &EngineGlobals) -> bool {
    let Some(pool) = global_name_pool(g) else {
        return false;
    };
    let Some(mgr) = ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C")
        .into_iter()
        .next()
    else {
        return true;
    };
    if mgr.is_null() || (*mgr).class_private.is_null() {
        return false;
    }
    let cls = &(*(*mgr).class_private).base;
    for prop in ["LevelsToLoad", "LevelsToUnload"] {
        if let Some(info) = resolve_property_offset(cls, pool, prop) {
            let addr = (mgr as usize).saturating_add(info.offset);
            if is_readable_range(addr, core::mem::size_of::<TArray<u8>>())
                && (*(addr as *const TArray<u8>)).len() > 0
            {
                return false;
            }
        }
    }
    true
}

unsafe fn read_streaming_package_name_ue(g: &EngineGlobals, obj: *mut UObject) -> Option<String> {
    let pool = global_name_pool(g)?;
    if let Some(f) = ue_ui::find_fn_on_obj(g, obj, "GetWorldAssetPackageFName") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, obj, f).is_ok() {
            if let Some(fnm) = p.read_prop::<FName>(g, f, "ReturnValue") {
                if !fnm.is_none() {
                    if let Some(s) = pool.resolve_name(fnm) {
                        if !s.is_empty() && !s.eq_ignore_ascii_case("None") {
                            return Some(s);
                        }
                    }
                }
            }
        }
    }
    if !obj.is_null() && !(*obj).class_private.is_null() {
        if let Some(info) =
            resolve_property_offset(&(*(*obj).class_private).base, pool, "PackageNameToLoad")
        {
            let ptr = (obj as *const u8).add(info.offset) as *const FName;
            if is_readable_range(ptr as usize, core::mem::size_of::<FName>()) {
                let fnm = *ptr;
                if !fnm.is_none() {
                    if let Some(s) = pool.resolve_name(fnm) {
                        if !s.is_empty() && !s.eq_ignore_ascii_case("None") {
                            return Some(s);
                        }
                    }
                }
            }
        }
    }
    None
}

unsafe fn call_bool_getter_ue(g: &EngineGlobals, obj: *mut UObject, fn_name: &str) -> Option<bool> {
    let f = ue_ui::find_fn_on_obj(g, obj, fn_name)?;
    let mut p = ue_ui::DynParams::new();
    p.call(g, obj, f).ok()?;
    p.read_prop::<u8>(g, f, "ReturnValue").map(|v| v != 0)
}

unsafe fn query_streaming_entry_ue(
    g: &EngineGlobals,
    obj: *mut UObject,
    name: &str,
) -> Option<LiveLightingEntry> {
    if obj.is_null() || !is_readable_range(obj as usize, core::mem::size_of::<UObject>()) {
        return None;
    }
    Some(LiveLightingEntry {
        name: name.to_string(),
        is_loaded: call_bool_getter_ue(g, obj, "IsLevelLoaded").unwrap_or(false),
        is_visible: call_bool_getter_ue(g, obj, "IsLevelVisible").unwrap_or(false),
        should_be_loaded: call_bool_getter_ue(g, obj, "ShouldBeLoaded").unwrap_or(false),
        is_pending: call_bool_getter_ue(g, obj, "IsStreamingStatePending").unwrap_or(false),
    })
}

unsafe fn set_level_streaming_active_ue(g: &EngineGlobals, obj: *mut UObject, active: bool) {
    with_mod_call_guard(|| {
        if active {
            if let Some(f) = ue_ui::find_fn_on_obj(g, obj, "SetShouldBeLoaded") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bInShouldBeLoaded", true);
                let _ = p.call(g, obj, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, obj, "SetShouldBeVisible") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bInShouldBeVisible", true);
                let _ = p.call(g, obj, f);
            }
        } else {
            if let Some(f) = ue_ui::find_fn_on_obj(g, obj, "SetShouldBeVisible") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bInShouldBeVisible", false);
                let _ = p.call(g, obj, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, obj, "SetShouldBeLoaded") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bInShouldBeLoaded", false);
                let _ = p.call(g, obj, f);
            }
        }
    });
}

unsafe fn sync_streaming_manager_loaded_levels_ue(g: &EngineGlobals) {
    with_mod_call_guard(|| {
        for mgr in ue_ui::find_live_objects_by_class(g, "BP_LevelStreamingManager_C") {
            if let Some(f) = ue_ui::find_fn_on_obj(g, mgr, "UpdateLoadedLevels") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.call(g, mgr, f);
            }
        }
    });
}

/// When loading a cross-zone fallback lighting sublevel (e.g. `Lighting_Suburb01Day` inside
/// `School`), hides any stray zone-specific `StaticMeshActor` or `InstancedFoliageActor` inside
/// the loaded lighting sublevel so distant background trees never float in another neighborhood,
/// while keeping `DirectionalLight`, `SkyLight`, `SkyAtmosphere`, `ExponentialHeightFog`,
/// `PostProcessVolume`, `BP_Sky_Sphere_C`, and `BP_WeatherFollower_C` 100% active.
unsafe fn hide_cross_zone_lighting_meshes_ue(g: &EngineGlobals, ls_obj: *mut UObject) {
    let Some(lvl_fn) = ue_ui::find_fn_on_obj(g, ls_obj, "GetLoadedLevel") else {
        return;
    };
    let mut p = ue_ui::DynParams::new();
    if p.call(g, ls_obj, lvl_fn).is_err() {
        return;
    }
    let Some(lvl) = p.read_prop::<*mut UObject>(g, lvl_fn, "ReturnValue") else {
        return;
    };
    if lvl.is_null() {
        return;
    }
    let mut hidden = 0usize;
    with_mod_call_guard(|| {
        for cls in ["StaticMeshActor", "InstancedFoliageActor"] {
            for actor in ue_ui::find_live_objects_by_class(g, cls) {
                if (*actor).outer_private != lvl {
                    continue;
                }
                if let Some(col_fn) = ue_ui::find_fn_on_obj(g, actor, "SetActorEnableCollision") {
                    let mut cp = ue_ui::DynParams::new();
                    let _ = cp.write_bool(g, col_fn, "bNewActorEnableCollision", false);
                    let _ = cp.call(g, actor, col_fn);
                }
                if let Some(hide_fn) = ue_ui::find_fn_on_obj(g, actor, "SetActorHiddenInGame") {
                    let mut hp = ue_ui::DynParams::new();
                    let _ = hp.write_bool(g, hide_fn, "bNewHidden", true);
                    let _ = hp.call(g, actor, hide_fn);
                }
                hidden += 1;
            }
        }
    });
    if hidden > 0 {
        logger::info(
            "TIME_OF_DAY",
            &format!("cross_zone_hidden_meshes count={hidden}"),
        );
    }
}

/// Live UE diagnostic dump for `coop_inspect_ue(target="lighting_sublevels")`.
pub unsafe fn inspect_lighting_sublevels_ue(g: &EngineGlobals) -> serde_json::Value {
    let (objs, source) = enumerate_gworld_streaming_objects_ue(g);
    let gworld_streaming_total = objs.len();
    let mut lighting = Vec::new();
    let mut loaded_lighting = Vec::new();
    let mut loaded_level_meshes = Vec::new();
    let static_meshes = ue_ui::find_live_objects_by_class(g, "StaticMeshActor");
    let foliage_actors = ue_ui::find_live_objects_by_class(g, "InstancedFoliageActor");
    for obj in objs {
        let Some(raw) = read_streaming_package_name_ue(g, obj) else {
            continue;
        };
        let short = short_sublevel_name(&raw);
        if !is_lighting_sublevel_name(short) {
            continue;
        }
        if let Some(e) = query_streaming_entry_ue(g, obj, short) {
            let mut sm_count = 0usize;
            let mut fol_count = 0usize;
            if e.is_loaded || e.is_visible || e.should_be_loaded {
                loaded_lighting.push(e.name.clone());
                if let Some(lvl_fn) = ue_ui::find_fn_on_obj(g, obj, "GetLoadedLevel") {
                    let mut p = ue_ui::DynParams::new();
                    if p.call(g, obj, lvl_fn).is_ok() {
                        if let Some(lvl) = p.read_prop::<*mut UObject>(g, lvl_fn, "ReturnValue") {
                            if !lvl.is_null() {
                                sm_count = static_meshes
                                    .iter()
                                    .filter(|&&a| (*a).outer_private == lvl)
                                    .count();
                                fol_count = foliage_actors
                                    .iter()
                                    .filter(|&&a| (*a).outer_private == lvl)
                                    .count();
                                loaded_level_meshes.push(serde_json::json!({
                                    "name": e.name,
                                    "static_mesh_actors": sm_count,
                                    "foliage_actors": fol_count,
                                }));
                            }
                        }
                    }
                }
            }
            lighting.push(serde_json::json!({
                "name": e.name,
                "raw": raw,
                "is_loaded": e.is_loaded,
                "is_visible": e.is_visible,
                "should_be_loaded": e.should_be_loaded,
                "is_pending": e.is_pending,
                "static_mesh_actors": sm_count,
                "foliage_actors": fol_count,
            }));
        }
    }
    let dir_lights = ue_ui::find_live_objects_by_class(g, "DirectionalLight").len();
    let sky_spheres = ue_ui::find_live_objects_by_class(g, "BP_Sky_Sphere_C").len();
    let sky_lights = ue_ui::find_live_objects_by_class(g, "SkyLight").len();
    serde_json::json!({
        "source": source,
        "gworld_streaming_total": gworld_streaming_total,
        "lighting_total": lighting.len(),
        "loaded_lighting_count": loaded_lighting.len(),
        "loaded_lighting": loaded_lighting,
        "loaded_level_meshes": loaded_level_meshes,
        "directional_lights": dir_lights,
        "sky_spheres": sky_spheres,
        "sky_lights": sky_lights,
        "entries": lighting,
    })
}
