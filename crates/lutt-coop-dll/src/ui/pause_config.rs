//! Pause Menu `"multiplayer"` button injection (`Widget_Pause_C`) & Night-Sky Constellation
//! Co-op Config Modal (`SESSION`, `SETTINGS`, `PLAYERS`, and Host/Mod `SANDBOX`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use lutt_protocol::messages::FlightMode;
use lutt_ue5::{
    slate_visibility, text_justify, EngineGlobals, FLinearColor, FWeakObjectPtr, UObject,
};
use serde::Serialize;

use crate::boot::MOD_VERSION;
use crate::logger;
use crate::ui::hud_toasts::sanitize_display_name;
use crate::ui::registry::{
    color_amber, color_coral, color_mint, darken_linear, encode_rgba_to_png,
    format_cutscene_skip_mode, format_lobby_privacy, format_map_display_name, format_travel_mode,
    generate_bean_avatar_png, is_within_garland_safe_bounds, ue_ui, ButtonStyleCache,
    CoopRenderModel, CoopUiRegistry, CoopWidgetRole, PauseCoopTab, COLOR_CARD_ELEVATED,
    COLOR_DIVIDER, COLOR_LILAC, COLOR_PILL_ACTIVE_DARK, COLOR_PILL_INACTIVE, COLOR_ROW_EVEN,
    COLOR_ROW_ODD, COLOR_SKY_BLUE, COLOR_TEXT_CREAM, COLOR_TEXT_ESPRESSO, COLOR_TEXT_STARLIGHT,
    COLOR_TEXT_SUBTITLE, COLOR_TEXT_WARM_GOLD, COLOR_TWILIGHT_CARD, SAFE_LEFT, SAFE_TOP,
    SAFE_WIDTH, SFX_CLOSE, SFX_OPEN,
};

#[derive(Debug, Clone, Serialize)]
pub struct PauseCoopModalSnapshot {
    pub pause_menu_detected: bool,
    pub pause_button_injections: u64,
    pub modal_open: bool,
    pub active_tab: PauseCoopTab,
    pub mounted_via: &'static str,
    pub roster_count: usize,
    pub max_players: u8,
    pub rooted_avatar_count: usize,
}

struct InjectedPauseButton {
    btn: FWeakObjectPtr,
    owner_pause: FWeakObjectPtr,
    style_cache: ButtonStyleCache,
}

pub struct PauseCoopUiState {
    pub modal_open: bool,
    pub active_tab: PauseCoopTab,
    pub pause_menu_detected: bool,
    pub pause_button_injections: u64,
    pub mounted_via: &'static str,
    pub modal_root: FWeakObjectPtr,
    pub inner_canvas: FWeakObjectPtr,
    pub status_banner_label: FWeakObjectPtr,
    pub needs_rebuild: bool,
    injected_pause_buttons: Vec<InjectedPauseButton>,
}

impl Default for PauseCoopUiState {
    fn default() -> Self {
        Self {
            modal_open: false,
            active_tab: PauseCoopTab::Session,
            pause_menu_detected: false,
            pause_button_injections: 0,
            mounted_via: "none",
            modal_root: FWeakObjectPtr::INVALID,
            inner_canvas: FWeakObjectPtr::INVALID,
            status_banner_label: FWeakObjectPtr::INVALID,
            needs_rebuild: false,
            injected_pause_buttons: Vec::new(),
        }
    }
}

/// Garland-safe bounding boxes audited by unit tests to ensure zero overlap with Night-Sky garlands.
pub const PAUSE_MODAL_AUDIT_RECTS: &[(f64, f64, f64, f64)] = &[
    (172.0, 126.0, 240.0, 34.0),   // Header title
    (426.0, 122.0, 690.0, 38.0),   // 4 tab pills (SESSION/SETTINGS/PLAYERS/SANDBOX)
    (1128.0, 129.0, 400.0, 26.0),  // Role / transport badge
    (1544.0, 122.0, 84.0, 38.0),   // Close pill
    (166.0, 184.0, 1466.0, 636.0), // Body container (incl. 8 player cards & Sandbox grid)
    (166.0, 842.0, 1466.0, 44.0),  // Footer status banner
];

/// Garland-safe bounding boxes for the Pause `SETTINGS` right column cards (X=914, W=718).
pub const SETTINGS_RIGHT_AUDIT_RECTS: &[(f64, f64, f64, f64)] = &[
    (914.0, 184.0, 718.0, 94.0),  // Head Bounce
    (914.0, 288.0, 718.0, 94.0),  // Player Nametags
    (914.0, 392.0, 718.0, 94.0),  // Allow Drop-In Join
    (914.0, 496.0, 718.0, 104.0), // Starlight Flight (strictly inside Y=244..810)
    (914.0, 610.0, 718.0, 88.0),  // Active Co-op Save Slot
    (914.0, 708.0, 718.0, 96.0),  // Co-op Settings Isolation
];

/// Garland-safe bounding boxes for every card and control inside the Night-Sky `SANDBOX` tab.
pub const SANDBOX_TAB_AUDIT_RECTS: &[(f64, f64, f64, f64)] = &[
    (166.0, 184.0, 1466.0, 46.0),  // Banner card
    (166.0, 244.0, 718.0, 142.0),  // Wallet & Cheer card
    (190.0, 326.0, 182.0, 42.0),   // +100 Coins
    (384.0, 326.0, 196.0, 42.0),   // +1,000 Coins
    (592.0, 326.0, 268.0, 42.0),   // Fill Zone Cheer (100%)
    (914.0, 244.0, 718.0, 142.0),  // Group Teleport card
    (938.0, 326.0, 320.0, 42.0),   // Summon All Players
    (166.0, 400.0, 1466.0, 136.0), // Instant Catalog Unlocks card
    (190.0, 474.0, 456.0, 44.0),   // Unlock All 66 Decorations
    (671.0, 474.0, 456.0, 44.0),   // Unlock All 36 Outfits
    (1152.0, 474.0, 456.0, 44.0),  // Unlock All Towns
    (166.0, 550.0, 1466.0, 268.0), // Live Sandbox Rules & Time of Day card
    (190.0, 628.0, 342.0, 50.0),   // Free Shopping toggle
    (548.0, 628.0, 342.0, 50.0),   // Unlimited Lights toggle
    (906.0, 628.0, 342.0, 50.0),   // Walk Speed cycle
    (1266.0, 628.0, 342.0, 50.0),  // Starlight Flight cycle
    (190.0, 742.0, 268.0, 52.0),   // Time of Day: AUTO
    (478.0, 742.0, 268.0, 52.0),   // Time of Day: DAY
    (765.0, 742.0, 268.0, 52.0),   // Time of Day: EVENING
    (1052.0, 742.0, 268.0, 52.0),  // Time of Day: NIGHT
    (1340.0, 742.0, 268.0, 52.0),  // Time of Day: SNOWY
];

pub fn verify_pause_modal_garland_safety() -> bool {
    PAUSE_MODAL_AUDIT_RECTS
        .iter()
        .chain(SETTINGS_RIGHT_AUDIT_RECTS.iter())
        .chain(SANDBOX_TAB_AUDIT_RECTS.iter())
        .all(|&(x, y, w, h)| is_within_garland_safe_bounds(x, y, w, h))
}

/// Returns `(fill, text)` Night-Sky pill colors for a given local `FlightMode`.
pub fn flight_mode_pill_colors(mode: FlightMode) -> (FLinearColor, FLinearColor) {
    match mode {
        FlightMode::Off => (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT),
        FlightMode::Gold => (COLOR_TEXT_WARM_GOLD, COLOR_TEXT_ESPRESSO),
        FlightMode::Silver => (COLOR_SKY_BLUE, COLOR_TEXT_ESPRESSO),
        FlightMode::Rgb => (COLOR_LILAC, COLOR_TEXT_ESPRESSO),
        FlightMode::Plain => (color_mint(0.92), COLOR_TEXT_ESPRESSO),
    }
}

/// Clamps `PauseCoopTab::Sandbox` back to `PauseCoopTab::Session` whenever the local player is not
/// authorized as Host or Moderator (e.g. non-Mod Guest or freshly demoted peer).
pub const fn effective_pause_tab(
    requested: PauseCoopTab,
    sandbox_authorized: bool,
) -> PauseCoopTab {
    match requested {
        PauseCoopTab::Sandbox if !sandbox_authorized => PauseCoopTab::Session,
        other => other,
    }
}

/// Computes visible header tabs (`SANDBOX` is only included for Host or promoted Moderators).
pub fn visible_pause_tabs(
    sandbox_authorized: bool,
    roster_len: usize,
    max_players: u8,
) -> Vec<(PauseCoopTab, String, f64, f64)> {
    let players_tab_lbl = format!("PLAYERS ({}/{})", roster_len.max(1), max_players);
    let mut tabs = vec![
        (PauseCoopTab::Session, "SESSION".to_string(), 426.0, 146.0),
        (PauseCoopTab::Settings, "SETTINGS".to_string(), 582.0, 148.0),
        (PauseCoopTab::Players, players_tab_lbl, 740.0, 210.0),
    ];
    if sandbox_authorized {
        tabs.push((PauseCoopTab::Sandbox, "SANDBOX".to_string(), 960.0, 156.0));
    }
    tabs
}

/// Cycles walk speed percentage across `100% -> 150% -> 200% -> 100%`.
pub const fn next_move_speed_pct(current: u16) -> u16 {
    if current < 150 {
        150
    } else if current < 200 {
        200
    } else {
        100
    }
}

/// Formats the Sandbox Walk Speed button label (`1.0x`, `1.5x`, `2.0x`).
pub fn format_walk_speed_label(move_speed_pct: u16) -> String {
    let clamped = lutt_protocol::clamp_move_speed_pct(move_speed_pct);
    match clamped {
        100 => "Walk Speed: 1.0x".to_string(),
        150 => "Walk Speed: 1.5x".to_string(),
        200 => "Walk Speed: 2.0x".to_string(),
        other => format!("Walk Speed: {:.1}x", (other as f32) / 100.0),
    }
}

/// Formats a player card role tag in the Pause `PLAYERS` tab so Guests see clean `[MOD]` badges.
pub const fn format_player_role_tag(is_host: bool, is_local: bool, is_mod: bool) -> &'static str {
    match (is_host, is_local, is_mod) {
        (true, true, _) => "  [HOST • YOU]",
        (true, false, _) => "  [HOST]",
        (false, true, true) => "  [MOD • YOU]",
        (false, true, false) => "  [YOU]",
        (false, false, true) => "  [MOD]",
        (false, false, false) => "",
    }
}

static INJECTED_PAUSE_MP_WIDGETS: OnceLock<Mutex<Vec<FWeakObjectPtr>>> = OnceLock::new();

fn pause_mp_widgets_lock() -> &'static Mutex<Vec<FWeakObjectPtr>> {
    INJECTED_PAUSE_MP_WIDGETS.get_or_init(|| Mutex::new(Vec::new()))
}

fn record_pause_menu_multiplayer_injected(pause_weak: FWeakObjectPtr) {
    if pause_weak.is_explicitly_null() {
        return;
    }
    if let Ok(mut list) = pause_mp_widgets_lock().lock() {
        if !list.contains(&pause_weak) {
            if list.len() >= 32 {
                list.remove(0);
            }
            list.push(pause_weak);
        }
    }
}

/// Returns `true` once `"multiplayer"` has been injected into this `Widget_Pause_C` instance so
/// `remap_ui` always appends `"controls"` directly after `"multiplayer"` in deterministic order.
pub fn is_pause_menu_multiplayer_injected(pause_weak: FWeakObjectPtr) -> bool {
    if pause_weak.is_explicitly_null() {
        return false;
    }
    pause_mp_widgets_lock()
        .lock()
        .is_ok_and(|list| list.contains(&pause_weak))
}

impl PauseCoopUiState {
    /// Detect `Widget_Pause_C`, inject `"multiplayer"` (or `"multiplayer (N/Max)"`) button beside
    /// `button_save` in its `VerticalBox`, and keep its live label & warm sky-blue tint refreshed.
    /// Returns `true` if at least one new `"multiplayer"` button was injected on this pass.
    pub unsafe fn try_inject_pause_menu(
        &mut self,
        g: &EngineGlobals,
        registry: &mut CoopUiRegistry,
        model: &CoopRenderModel,
    ) -> bool {
        if crate::sync::is_local_loading_screen() {
            return false;
        }
        let mut injected_any = false;
        let btn_label = if model.in_session {
            format!(
                "multiplayer ({}/{})",
                model.roster.len().max(1),
                model.config.max_players
            )
        } else {
            "multiplayer".to_string()
        };
        let base_col = COLOR_SKY_BLUE;
        let shadow_col = darken_linear(base_col, 0.56);

        self.injected_pause_buttons.retain_mut(|entry| {
            let Some(btn) = ue_ui::resolve_weak(g, entry.btn) else {
                entry.style_cache.reset();
                return false;
            };
            if (*btn).is_being_destroyed() {
                entry.style_cache.reset();
                return false;
            }
            let Some(pause_widget) = ue_ui::resolve_weak(g, entry.owner_pause) else {
                entry.style_cache.reset();
                return false;
            };
            if !ue_ui::is_widget_active_in_viewport(g, pause_widget) {
                return true;
            }
            if entry.style_cache.mark_if_dirty(
                btn as usize,
                &btn_label,
                base_col,
                shadow_col,
                Some(COLOR_TEXT_ESPRESSO),
            ) {
                let _ = ue_ui::set_button_label(g, btn, &btn_label, Some(COLOR_TEXT_ESPRESSO));
                ue_ui::set_button_colors(g, btn, base_col, shadow_col);
            }
            true
        });

        let pauses: Vec<*mut UObject> = ue_ui::find_live_objects_by_class(g, "Widget_Pause_C")
            .into_iter()
            .filter(|&w| ue_ui::is_widget_active_in_viewport(g, w))
            .collect();
        self.pause_menu_detected = !pauses.is_empty();
        let Some(world) = ue_ui::get_live_gworld(g) else { return false };
        let Some(pc) = ue_ui::get_primary_player_controller(g, world) else { return false };

        for pause_widget in pauses {
            let pause_weak = ue_ui::make_weak(g, pause_widget);
            if pause_weak.is_explicitly_null()
                || registry.injected_pause_menus.contains(&pause_weak)
            {
                continue;
            }
            let Some(ref_btn) = ue_ui::read_obj_prop(g, pause_widget, "button_save")
                .or_else(|| ue_ui::read_obj_prop(g, pause_widget, "button_options"))
            else {
                continue;
            };
            let Some(get_parent) = ue_ui::find_fn_on_obj(g, ref_btn, "GetParent") else {
                continue;
            };
            let mut gp = ue_ui::DynParams::new();
            if gp.call(g, ref_btn, get_parent).is_err() {
                continue;
            }
            let Some(parent_panel) = gp.read_prop::<*mut UObject>(g, get_parent, "ReturnValue")
            else {
                continue;
            };
            if parent_panel.is_null() {
                continue;
            }

            let btn_cls = (*ref_btn).class_private;
            let Some(new_btn) = ue_ui::create_user_widget(g, world, btn_cls, pc) else {
                continue;
            };
            if ue_ui::add_child_to_panel(g, parent_panel, new_btn).is_some() {
                let _ = ue_ui::set_button_label(g, new_btn, &btn_label, Some(COLOR_TEXT_ESPRESSO));
                ue_ui::set_button_colors(g, new_btn, base_col, shadow_col);
                let btn_weak = ue_ui::make_weak(g, new_btn);
                registry.register(btn_weak, CoopWidgetRole::PauseMultiplayerButton);
                registry.injected_pause_menus.push(pause_weak);
                record_pause_menu_multiplayer_injected(pause_weak);
                injected_any = true;
                self.injected_pause_buttons.push(InjectedPauseButton {
                    btn: btn_weak,
                    owner_pause: pause_weak,
                    style_cache: ButtonStyleCache::recorded(
                        new_btn as usize,
                        &btn_label,
                        base_col,
                        shadow_col,
                        Some(COLOR_TEXT_ESPRESSO),
                    ),
                });
                self.pause_button_injections = self.pause_button_injections.saturating_add(1);
                logger::info(
                    "COOP_UI",
                    &format!(
                        "pause_multiplayer_button_injected count={}",
                        self.pause_button_injections
                    ),
                );
            }
        }
        injected_any
    }

    pub unsafe fn mount_or_refresh(
        &mut self,
        g: &EngineGlobals,
        registry: &mut CoopUiRegistry,
        textures: &mut HashMap<String, FWeakObjectPtr>,
        model: &CoopRenderModel,
    ) {
        if crate::sync::is_local_loading_screen() {
            self.needs_rebuild = true;
            return;
        }
        let Some(world) = ue_ui::get_live_gworld(g) else {
            self.mounted_via = "headless_state_only";
            self.modal_open = true;
            return;
        };
        let Some(pc) = ue_ui::get_primary_player_controller(g, world) else {
            self.mounted_via = "headless_state_only";
            self.modal_open = true;
            return;
        };

        let existing = ue_ui::resolve_weak(g, self.modal_root);
        let first_mount = existing.is_none();

        let (wt, inner) = if let Some(m) = existing {
            let Some(wt) = ue_ui::read_obj_prop(g, m, "WidgetTree") else {
                self.unmount(g, registry);
                return;
            };
            let Some(inner) = ue_ui::resolve_weak(g, self.inner_canvas) else {
                self.unmount(g, registry);
                return;
            };
            ue_ui::clear_panel_children(g, inner);
            registry.clear_pause_modal_entries();
            (wt, inner)
        } else {
            registry.clear_pause_modal_entries();
            let Some((m, wt, inner)) = ue_ui::mount_night_sky_shell(g, world, pc, textures, 104)
            else {
                self.mounted_via = "create_failed_state_only";
                self.modal_open = true;
                return;
            };
            self.modal_root = ue_ui::make_weak(g, m);
            self.inner_canvas = ue_ui::make_weak(g, inner);
            self.mounted_via = "UUserWidget::AddToViewport(104)";
            (wt, inner)
        };

        self.active_tab = effective_pause_tab(self.active_tab, model.local_is_sandbox_authorized);
        build_pause_coop_contents(
            g,
            world,
            pc,
            wt,
            inner,
            self.active_tab,
            registry,
            textures,
            model,
            &mut self.status_banner_label,
        );

        self.modal_open = true;
        self.needs_rebuild = false;
        if first_mount {
            ue_ui::play_wwise_sfx(g, world, SFX_OPEN);
            logger::info(
                "COOP_UI",
                &format!(
                    "pause_coop_modal_opened tab={:?} via={}",
                    self.active_tab, self.mounted_via
                ),
            );
        }
    }

    pub unsafe fn unmount(&mut self, g: &EngineGlobals, registry: &mut CoopUiRegistry) {
        if let Some(modal) = ue_ui::resolve_weak(g, self.modal_root) {
            let _ = ue_ui::remove_from_parent(g, modal);
            if let Some(world) = ue_ui::get_live_gworld(g) {
                ue_ui::play_wwise_sfx(g, world, SFX_CLOSE);
            }
            logger::info("COOP_UI", "pause_coop_modal_closed via=RemoveFromParent");
        }
        registry.clear_pause_modal_entries();
        self.modal_root = FWeakObjectPtr::INVALID;
        self.inner_canvas = FWeakObjectPtr::INVALID;
        self.status_banner_label = FWeakObjectPtr::INVALID;
        self.modal_open = false;
        self.needs_rebuild = false;
    }

    pub fn snapshot(
        &self,
        model: &CoopRenderModel,
        textures: &HashMap<String, FWeakObjectPtr>,
    ) -> PauseCoopModalSnapshot {
        let rooted_avatar_count = textures.keys().filter(|k| k.starts_with("avatar:")).count();
        PauseCoopModalSnapshot {
            pause_menu_detected: self.pause_menu_detected,
            pause_button_injections: self.pause_button_injections,
            modal_open: self.modal_open,
            active_tab: effective_pause_tab(self.active_tab, model.local_is_sandbox_authorized),
            mounted_via: self.mounted_via,
            roster_count: model.roster.len(),
            max_players: model.config.max_players,
            rooted_avatar_count,
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_pause_coop_contents(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    tab: PauseCoopTab,
    registry: &mut CoopUiRegistry,
    textures: &mut HashMap<String, FWeakObjectPtr>,
    model: &CoopRenderModel,
    status_banner_label: &mut FWeakObjectPtr,
) {
    // --- Header Bar (Y=122..160) ---
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "CO-OP SESSION",
        172.0,
        126.0,
        240.0,
        34.0,
        COLOR_TEXT_WARM_GOLD,
        20.0,
        true,
        text_justify::LEFT,
    );

    let active_tab = effective_pause_tab(tab, model.local_is_sandbox_authorized);
    let tabs = visible_pause_tabs(
        model.local_is_sandbox_authorized,
        model.roster.len(),
        model.config.max_players,
    );
    for (t, lbl, tx, tw) in tabs {
        let active = t == active_tab;
        let (fill, tcol) = if active {
            (COLOR_PILL_ACTIVE_DARK, COLOR_TEXT_WARM_GOLD)
        } else {
            (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
        };
        if let Some(vis) = ue_ui::add_night_sky_button(
            g,
            world,
            pc,
            wt,
            inner,
            &lbl,
            tx,
            SAFE_TOP,
            tw,
            38.0,
            fill,
            tcol,
            13.5,
        ) {
            registry.register(vis.btn, CoopWidgetRole::PauseTab(t));
            if active {
                ue_ui::add_active_tab_accent(g, wt, inner, tx, SAFE_TOP, tw, 38.0);
            }
        }
    }

    let role_badge = if model.is_host {
        format!("HOST  •  {}", model.active_transport_label)
    } else if model.in_session && model.local_is_sandbox_authorized {
        format!("MOD  •  {}", model.active_transport_label)
    } else if model.in_session {
        format!("GUEST  •  {}", model.active_transport_label)
    } else {
        format!("SOLO  •  {}", model.active_transport_label)
    };
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &role_badge,
        1128.0,
        129.0,
        400.0,
        26.0,
        COLOR_TEXT_SUBTITLE,
        13.0,
        false,
        text_justify::RIGHT,
    );

    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "CLOSE",
        1544.0,
        SAFE_TOP,
        84.0,
        38.0,
        color_coral(0.92),
        COLOR_TEXT_CREAM,
        13.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::PauseClose);
    }

    if let Some(div) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
        ue_ui::set_border_color(g, div, COLOR_DIVIDER);
        ue_ui::set_widget_visibility(g, div, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_ui::add_child_to_canvas(g, inner, div, SAFE_LEFT, 168.0, SAFE_WIDTH, 1.5);
    }

    match active_tab {
        PauseCoopTab::Session => build_session_tab(g, world, pc, wt, inner, registry, model),
        PauseCoopTab::Settings => build_settings_tab(g, world, pc, wt, inner, registry, model),
        PauseCoopTab::Players => {
            build_players_tab(g, world, pc, wt, inner, registry, textures, model)
        }
        PauseCoopTab::Sandbox => build_sandbox_tab(g, world, pc, wt, inner, registry, model),
    }

    // --- Footer Status Banner (Y=842..886) ---
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        842.0,
        SAFE_WIDTH,
        44.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    if let Some(tb) = ue_ui::add_label(
        g,
        wt,
        inner,
        &model.status_banner,
        184.0,
        851.0,
        1236.0,
        26.0,
        COLOR_TEXT_STARLIGHT,
        13.5,
        false,
        text_justify::LEFT,
    ) {
        *status_banner_label = ue_ui::make_weak(g, tb);
    }
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &format!("LUTT-Coop v{MOD_VERSION}"),
        1432.0,
        851.0,
        182.0,
        26.0,
        COLOR_TEXT_WARM_GOLD,
        12.5,
        true,
        text_justify::RIGHT,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_session_tab(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    model: &CoopRenderModel,
) {
    // Left Session Status Card
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        184.0,
        760.0,
        420.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "LIVE SESSION STATUS",
        190.0,
        198.0,
        460.0,
        28.0,
        COLOR_TEXT_WARM_GOLD,
        16.0,
        true,
        text_justify::LEFT,
    );

    let role_val = if model.is_host {
        "Host (Session Leader)"
    } else if model.in_session {
        "Guest"
    } else {
        "Solo / Idle"
    };
    let code_val = model
        .active_join_code
        .as_deref()
        .or(model.active_lan_endpoint.as_deref())
        .unwrap_or("No active room code");
    let slot_val = model
        .active_or_selected_slot_display_name()
        .unwrap_or("None (Solo saves protected)");
    let rows: [(&str, String); 6] = [
        ("ROLE", role_val.to_string()),
        ("CURRENT ZONE", format_map_display_name(&model.current_zone)),
        ("TRANSPORT", model.active_transport_label.clone()),
        ("ROOM CODE / IP", code_val.to_string()),
        ("CO-OP SAVE SLOT", slot_val.to_string()),
        (
            "PLAYERS",
            format!("{} / {}", model.roster.len().max(1), model.config.max_players),
        ),
    ];
    for (i, (k, v)) in rows.into_iter().enumerate() {
        let ry = 244.0 + (i as f64) * 56.0;
        let bg = if i % 2 == 0 { COLOR_ROW_EVEN } else { COLOR_ROW_ODD };
        ue_ui::add_night_sky_card(g, wt, inner, 186.0, ry, 720.0, 46.0, bg, false);
        let _ = ue_ui::add_label(
            g, wt, inner, k, 204.0, ry + 11.0, 220.0, 24.0, COLOR_TEXT_SUBTITLE, 12.5, true,
            text_justify::LEFT,
        );
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &v,
            436.0,
            ry + 10.0,
            450.0,
            26.0,
            if i == 3 { COLOR_TEXT_WARM_GOLD } else { COLOR_TEXT_STARLIGHT },
            14.0,
            i == 3,
            text_justify::RIGHT,
        );
    }

    // Right Session Actions Card
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        946.0,
        184.0,
        686.0,
        420.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "SESSION ACTIONS",
        970.0,
        198.0,
        460.0,
        28.0,
        COLOR_TEXT_WARM_GOLD,
        16.0,
        true,
        text_justify::LEFT,
    );

    if model.is_host {
        let actions: [(&str, lutt_ue5::FLinearColor, lutt_ue5::FLinearColor, CoopWidgetRole); 5] = [
            ("invite steam friends", COLOR_LILAC, COLOR_TEXT_ESPRESSO, CoopWidgetRole::PauseInviteFriends),
            ("copy code / ip", COLOR_SKY_BLUE, COLOR_TEXT_ESPRESSO, CoopWidgetRole::PauseCopyCode),
            ("save co-op world", color_mint(0.94), COLOR_TEXT_ESPRESSO, CoopWidgetRole::PauseSaveWorld),
            ("leave & migrate host", color_amber(0.92), COLOR_TEXT_ESPRESSO, CoopWidgetRole::PauseLeaveOrMigrate),
            ("disband session", color_coral(0.92), COLOR_TEXT_CREAM, CoopWidgetRole::PauseDisband),
        ];
        for (i, (lbl, fill, tcol, role)) in actions.into_iter().enumerate() {
            let ay = 242.0 + (i as f64) * 68.0;
            if let Some(vis) = ue_ui::add_night_sky_button(
                g, world, pc, wt, inner, lbl, 970.0, ay, 638.0, 54.0, fill, tcol, 15.0,
            ) {
                registry.register(vis.btn, role);
            }
        }
    } else if model.in_session {
        let guest_actions: [(&str, lutt_ue5::FLinearColor, lutt_ue5::FLinearColor, CoopWidgetRole); 2] = [
            ("copy code / ip", COLOR_SKY_BLUE, COLOR_TEXT_ESPRESSO, CoopWidgetRole::PauseCopyCode),
            ("leave session", color_coral(0.92), COLOR_TEXT_CREAM, CoopWidgetRole::PauseLeaveSession),
        ];
        for (i, (lbl, fill, tcol, role)) in guest_actions.into_iter().enumerate() {
            let ay = 242.0 + (i as f64) * 68.0;
            if let Some(vis) = ue_ui::add_night_sky_button(
                g, world, pc, wt, inner, lbl, 970.0, ay, 638.0, 54.0, fill, tcol, 15.0,
            ) {
                registry.register(vis.btn, role);
            }
        }
        ue_ui::add_night_sky_card(
            g,
            wt,
            inner,
            970.0,
            394.0,
            638.0,
            182.0,
            COLOR_CARD_ELEVATED,
            false,
        );
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            "Connected as Guest.\nWorld saving, host migration, and session disband are managed by the Host. Your local options stay preserved.",
            992.0,
            416.0,
            594.0,
            132.0,
            COLOR_TEXT_SUBTITLE,
            13.0,
            false,
            text_justify::LEFT,
        );
    } else {
        ue_ui::add_night_sky_card(
            g,
            wt,
            inner,
            970.0,
            242.0,
            638.0,
            148.0,
            COLOR_CARD_ELEVATED,
            false,
        );
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            "Not currently in an active co-op session.\nHost or join a town from the Main Menu Multiplayer screen.",
            992.0,
            266.0,
            594.0,
            100.0,
            COLOR_TEXT_SUBTITLE,
            13.5,
            false,
            text_justify::LEFT,
        );
    }

    // Bottom Save Isolation & Relay Health Card (Y=622..818)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        622.0,
        SAFE_WIDTH,
        198.0,
        COLOR_CARD_ELEVATED,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "SAVE ISOLATION & NETWORK RELAY",
        190.0,
        638.0,
        560.0,
        26.0,
        COLOR_TEXT_WARM_GOLD,
        14.5,
        true,
        text_justify::LEFT,
    );
    let iso_line = if model.save_iso_active {
        format!(
            "Co-op Save Isolation ACTIVE  •  Folder: {}  •  Solo saves stay read-only & protected",
            model.save_iso_prefix.as_deref().unwrap_or("Coop/")
        )
    } else {
        "Co-op Save Isolation STANDBY  •  Solo saves untouched until a Co-op slot is entered.".to_string()
    };
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &iso_line,
        190.0,
        680.0,
        1418.0,
        28.0,
        color_mint(1.0),
        14.0,
        true,
        text_justify::LEFT,
    );
    let persona_shown = if !model.steam_persona.trim().is_empty() {
        model.steam_persona.as_str()
    } else {
        model
            .roster
            .iter()
            .find(|p| p.is_local)
            .map(|p| p.display_name.as_str())
            .unwrap_or("Local Player")
    };
    let net_line = format!(
        "Steam Relay: {}   •   Player: {}   •   Config: CoopMod/config.toml (separate from solo saves)",
        model.relay_status, persona_shown
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &net_line,
        190.0,
        724.0,
        1418.0,
        26.0,
        COLOR_TEXT_SUBTITLE,
        13.0,
        false,
        text_justify::LEFT,
    );
}

/// Returns `true` when `role` is a Host-only session setting that should appear dimmed/read-only
/// on a Guest's Pause `SETTINGS` tab (while keeping local `PLAYER NAMETAGS` fully editable).
pub const fn is_guest_readonly_setting(
    in_session: bool,
    is_host: bool,
    role: &CoopWidgetRole,
) -> bool {
    if !in_session || is_host {
        return false;
    }
    matches!(
        role,
        CoopWidgetRole::PauseMaxPlayersDec
            | CoopWidgetRole::PauseMaxPlayersInc
            | CoopWidgetRole::PauseCyclePrivacy
            | CoopWidgetRole::PauseCycleTravelMode
            | CoopWidgetRole::PauseToggleWarp
            | CoopWidgetRole::PauseCycleSkipMode
            | CoopWidgetRole::PauseToggleHeadBounce
            | CoopWidgetRole::PauseToggleDropIn
    )
}

/// Formats a Pause `SETTINGS` card header so Guests immediately see which controls are
/// Host-controlled (`(HOST)`) versus locally editable (`(LOCAL)`).
pub fn format_setting_card_title(base: &str, guest_ro: bool, is_local_setting: bool) -> String {
    if !guest_ro {
        base.to_string()
    } else if is_local_setting {
        format!("{base}  (LOCAL)")
    } else {
        format!("{base}  (HOST)")
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_settings_tab(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    model: &CoopRenderModel,
) {
    let guest_ro = model.in_session && !model.is_host;
    let host_title_col = if guest_ro {
        darken_linear(COLOR_TEXT_WARM_GOLD, 0.72)
    } else {
        COLOR_TEXT_WARM_GOLD
    };
    let host_sub_col = if guest_ro {
        darken_linear(COLOR_TEXT_SUBTITLE, 0.78)
    } else {
        COLOR_TEXT_SUBTITLE
    };
    let mut ro_card_bg = darken_linear(COLOR_TWILIGHT_CARD, 0.82);
    ro_card_bg.a = 0.72;
    let host_btn_opacity = if guest_ro { 0.56 } else { 1.0 };

    // Left Column (X=166, W=718, 5 rows Y=184..772)
    // 1. MAX PLAYERS (2..8 with - / value / + stepper)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        166.0,
        184.0,
        718.0,
        106.0,
        if guest_ro { ro_card_bg } else { COLOR_TWILIGHT_CARD },
        !guest_ro,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        if guest_ro { "MAX PLAYERS  (HOST)" } else { "MAX PLAYERS (2-8)" },
        188.0,
        200.0,
        380.0,
        26.0,
        host_title_col,
        14.0,
        true,
        text_justify::LEFT,
    );
    let _ = ue_ui::add_wrapped_label(
        g,
        wt,
        inner,
        if guest_ro {
            "Managed by Host (read-only for Guests)."
        } else {
            "Host-editable live; updates Steam Lobby limit immediately."
        },
        188.0,
        234.0,
        412.0,
        44.0,
        host_sub_col,
        11.5,
        false,
        text_justify::LEFT,
    );
    let stepper_fill = if guest_ro {
        darken_linear(COLOR_PILL_INACTIVE, 0.65)
    } else {
        COLOR_PILL_INACTIVE
    };
    let stepper_txt = if guest_ro {
        COLOR_TEXT_SUBTITLE
    } else {
        COLOR_TEXT_STARLIGHT
    };
    if let Some(vis) = ue_ui::add_night_sky_button(
        g, world, pc, wt, inner, "-", 626.0, 212.0, 54.0, 48.0, stepper_fill,
        stepper_txt, 18.0,
    ) {
        if guest_ro {
            ue_ui::set_modal_button_opacity(g, &vis, host_btn_opacity);
        }
        registry.register(vis.btn, CoopWidgetRole::PauseMaxPlayersDec);
    }
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &format!("{}", model.config.max_players),
        686.0,
        220.0,
        116.0,
        32.0,
        host_title_col,
        20.0,
        true,
        text_justify::CENTER,
    );
    if let Some(vis) = ue_ui::add_night_sky_button(
        g, world, pc, wt, inner, "+", 808.0, 212.0, 54.0, 48.0, stepper_fill,
        stepper_txt, 18.0,
    ) {
        if guest_ro {
            ue_ui::set_modal_button_opacity(g, &vis, host_btn_opacity);
        }
        registry.register(vis.btn, CoopWidgetRole::PauseMaxPlayersInc);
    }

    let left_rows: [(&str, &str, String, CoopWidgetRole); 4] = [
        (
            "LOBBY PRIVACY",
            "Private / Friends Only / Public (live Steam lobby sync)",
            format_lobby_privacy(model.config.lobby_privacy).to_string(),
            CoopWidgetRole::PauseCyclePrivacy,
        ),
        (
            "TRAVEL MODE",
            "Free Roam across zones or Follow Host party travel",
            format_travel_mode(model.config.travel_mode).to_string(),
            CoopWidgetRole::PauseCycleTravelMode,
        ),
        (
            "WARP TO PLAYER",
            "Allow party members to warp directly to another player",
            if model.warp_enabled { "Allowed".to_string() } else { "Host Only".to_string() },
            CoopWidgetRole::PauseToggleWarp,
        ),
        (
            "CUTSCENE VOTE-TO-SKIP",
            "Unanimous / Majority (>50%) / Host Only / Anyone",
            format_cutscene_skip_mode(model.config.cutscene_skip_mode).to_string(),
            CoopWidgetRole::PauseCycleSkipMode,
        ),
    ];
    for (i, (title, sub, val, role)) in left_rows.into_iter().enumerate() {
        let ry = 304.0 + (i as f64) * 120.0;
        let ro = is_guest_readonly_setting(model.in_session, model.is_host, &role);
        let shown_title = format_setting_card_title(title, ro, false);
        ue_ui::add_night_sky_card(
            g,
            wt,
            inner,
            166.0,
            ry,
            718.0,
            106.0,
            if ro { ro_card_bg } else { COLOR_TWILIGHT_CARD },
            !ro,
        );
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &shown_title,
            188.0,
            ry + 16.0,
            420.0,
            26.0,
            if ro { host_title_col } else { COLOR_TEXT_WARM_GOLD },
            14.0,
            true,
            text_justify::LEFT,
        );
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            sub,
            188.0,
            ry + 48.0,
            416.0,
            44.0,
            if ro { host_sub_col } else { COLOR_TEXT_SUBTITLE },
            11.5,
            false,
            text_justify::LEFT,
        );
        let fill = if ro {
            darken_linear(COLOR_PILL_ACTIVE_DARK, 0.62)
        } else {
            COLOR_PILL_ACTIVE_DARK
        };
        let tcol = if ro {
            COLOR_TEXT_SUBTITLE
        } else {
            COLOR_TEXT_WARM_GOLD
        };
        if let Some(vis) = ue_ui::add_night_sky_button(
            g,
            world,
            pc,
            wt,
            inner,
            &val,
            626.0,
            ry + 29.0,
            236.0,
            48.0,
            fill,
            tcol,
            13.5,
        ) {
            if ro {
                ue_ui::set_modal_button_opacity(g, &vis, host_btn_opacity);
            }
            registry.register(vis.btn, role);
        }
    }

    // Right Column (X=914, W=718, strictly inside Y=184..810)
    let right_toggles: [(&str, &str, bool, CoopWidgetRole); 3] = [
        (
            "HEAD BOUNCE",
            "Cozy friendly bounce off teammates' heads",
            model.config.head_bounce,
            CoopWidgetRole::PauseToggleHeadBounce,
        ),
        (
            "PLAYER NAMETAGS",
            "World-projected HUD name badges (auto-hidden in cutscenes/Photo Mode)",
            model.config.nametags,
            CoopWidgetRole::PauseToggleNametags,
        ),
        (
            "ALLOW DROP-IN JOIN",
            "Let invited friends join while world is already in progress",
            model.config.allow_drop_in,
            CoopWidgetRole::PauseToggleDropIn,
        ),
    ];
    for (i, (title, sub, on, role)) in right_toggles.into_iter().enumerate() {
        let ry = 184.0 + (i as f64) * 104.0;
        let ro = is_guest_readonly_setting(model.in_session, model.is_host, &role);
        let is_local_setting = !ro && guest_ro;
        let shown_title = format_setting_card_title(title, guest_ro, is_local_setting);
        ue_ui::add_night_sky_card(
            g,
            wt,
            inner,
            914.0,
            ry,
            718.0,
            94.0,
            if ro { ro_card_bg } else { COLOR_TWILIGHT_CARD },
            !ro,
        );
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &shown_title,
            936.0,
            ry + 14.0,
            456.0,
            24.0,
            if ro { host_title_col } else { COLOR_TEXT_WARM_GOLD },
            14.0,
            true,
            text_justify::LEFT,
        );
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            sub,
            936.0,
            ry + 42.0,
            456.0,
            40.0,
            if ro { host_sub_col } else { COLOR_TEXT_SUBTITLE },
            11.5,
            false,
            text_justify::LEFT,
        );
        let (lbl, mut fill, mut tcol) = if on {
            ("ON", color_mint(0.92), COLOR_TEXT_ESPRESSO)
        } else {
            ("OFF", COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
        };
        if ro {
            fill = darken_linear(fill, 0.52);
            tcol = COLOR_TEXT_SUBTITLE;
        }
        if let Some(vis) = ue_ui::add_night_sky_button(
            g, world, pc, wt, inner, lbl, 1418.0, ry + 23.0, 192.0, 48.0, fill, tcol, 14.0,
        ) {
            if ro {
                ue_ui::set_modal_button_opacity(g, &vis, host_btn_opacity);
            }
            registry.register(vis.btn, role);
        }
    }

    // Personal Starlight Flight card (editable by Host, Guests, and Solo alike).
    let flight_title = format_setting_card_title("STARLIGHT FLIGHT", guest_ro, true);
    let (fl_fill, fl_tcol) = flight_mode_pill_colors(model.config.flight_mode);
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        914.0,
        496.0,
        718.0,
        104.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &flight_title,
        936.0,
        510.0,
        440.0,
        24.0,
        COLOR_TEXT_WARM_GOLD,
        14.0,
        true,
        text_justify::LEFT,
    );
    let _ = ue_ui::add_wrapped_label(
        g,
        wt,
        inner,
        "Double-tap Space/A or F | Shift/L3 Boost\nCycles OFF, Gold, Silver, RGB, Plain (saved locally).",
        936.0,
        538.0,
        440.0,
        48.0,
        COLOR_TEXT_SUBTITLE,
        11.2,
        false,
        text_justify::LEFT,
    );
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        model.config.flight_mode.label(),
        1388.0,
        524.0,
        222.0,
        48.0,
        fl_fill,
        fl_tcol,
        14.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::PauseCycleFlightMode);
    }

    // Read-only active Co-op Save Slot card
    ue_ui::add_night_sky_card(g, wt, inner, 914.0, 610.0, 718.0, 88.0, COLOR_CARD_ELEVATED, true);
    let _ = ue_ui::add_label(
        g, wt, inner, "CO-OP SAVE SLOT (SWITCH AT MAIN MENU)", 936.0, 622.0, 670.0, 24.0,
        COLOR_TEXT_WARM_GOLD, 13.5, true, text_justify::LEFT,
    );
    let slot_txt = model
        .active_or_selected_slot_display_name()
        .unwrap_or("No active co-op slot");
    let _ = ue_ui::add_label(
        g, wt, inner, slot_txt, 936.0, 652.0, 640.0, 28.0, COLOR_TEXT_STARLIGHT, 15.0, true,
        text_justify::LEFT,
    );

    // Save-pollution protection notice card (inset well inside SAFE_RIGHT=1632 with autowrap)
    ue_ui::add_night_sky_card(g, wt, inner, 914.0, 708.0, 718.0, 96.0, COLOR_TWILIGHT_CARD, false);
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "CO-OP SETTINGS ISOLATION",
        936.0,
        720.0,
        460.0,
        24.0,
        color_mint(1.0),
        13.0,
        true,
        text_justify::LEFT,
    );
    let iso_sub = if guest_ro {
        "Host controls dimmed session rules; Nametags and Flight are local.\nSaved to CoopMod/config.toml. Solo user_0.sav stays untouched."
    } else {
        "Saved atomically to CoopMod/config.toml.\nCo-op settings never write to solo user_0.sav."
    };
    let _ = ue_ui::add_wrapped_label(
        g,
        wt,
        inner,
        iso_sub,
        936.0,
        748.0,
        650.0,
        48.0,
        COLOR_TEXT_SUBTITLE,
        11.2,
        false,
        text_justify::LEFT,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_players_tab(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    textures: &mut HashMap<String, FWeakObjectPtr>,
    model: &CoopRenderModel,
) {
    if model.roster.is_empty() {
        ue_ui::add_night_sky_card(
            g,
            wt,
            inner,
            SAFE_LEFT,
            184.0,
            SAFE_WIDTH,
            140.0,
            COLOR_TWILIGHT_CARD,
            true,
        );
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            "No connected co-op peers yet — invite Steam friends or host a LAN session from the SESSION tab.",
            190.0,
            234.0,
            1418.0,
            34.0,
            COLOR_TEXT_SUBTITLE,
            15.0,
            false,
            text_justify::CENTER,
        );
        return;
    }

    // 2 columns x 4 rows (8 cards max), all strictly within X=166..1632, Y=184..804.
    for (i, peer) in model.roster.iter().take(8).enumerate() {
        let col = i / 4;
        let row = i % 4;
        let cx = 166.0 + (col as f64) * 748.0;
        let cy = 184.0 + (row as f64) * 158.0;
        let bg = if row % 2 == 0 {
            COLOR_TWILIGHT_CARD
        } else {
            COLOR_CARD_ELEVATED
        };
        ue_ui::add_night_sky_card(g, wt, inner, cx, cy, 718.0, 144.0, bg, peer.is_host);

        // 48x48 Steam Small Avatar (`GetSmallFriendAvatar` + `GetImageRGBA`) or cozy Bean silhouette
        if let Some(av_img) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Image") {
            let png = peer
                .avatar_rgba
                .as_ref()
                .and_then(|(w, h, rgba)| encode_rgba_to_png(*w, *h, rgba))
                .unwrap_or_else(|| generate_bean_avatar_png(peer.steam_id ^ (peer.peer_id as u64)));
            let tex_key = format!("avatar:{}:{}", peer.steam_id, peer.peer_id);
            if let Some(tex) = ue_ui::ensure_rooted_texture(g, world, textures, &tex_key, &png) {
                ue_ui::set_image_texture(g, av_img, tex);
            }
            ue_ui::set_widget_visibility(g, av_img, slate_visibility::HIT_TEST_INVISIBLE);
            let _ = ue_ui::add_child_to_canvas(g, inner, av_img, cx + 18.0, cy + 20.0, 48.0, 48.0);
        }

        // Persona Name + Role Tag (`[HOST]`, `[MOD]`, `[YOU]`)
        let role_tag = format_player_role_tag(peer.is_host, peer.is_local, peer.is_mod);
        let clean_name = sanitize_display_name(&peer.display_name, 24);
        let shown_name = if clean_name.is_empty() {
            "Player"
        } else {
            clean_name.as_str()
        };
        let title = format!("{shown_name}{role_tag}");
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &title,
            cx + 80.0,
            cy + 18.0,
            450.0,
            28.0,
            if peer.is_host || peer.is_mod {
                COLOR_TEXT_WARM_GOLD
            } else {
                COLOR_TEXT_STARLIGHT
            },
            15.5,
            true,
            text_justify::LEFT,
        );

        // Zone + Ready Status
        let zone_sub = format!(
            "Zone: {}   •   {}",
            format_map_display_name(&peer.zone),
            if peer.ready { "Ready" } else { "Loading" }
        );
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &zone_sub,
            cx + 80.0,
            cy + 50.0,
            450.0,
            24.0,
            COLOR_TEXT_SUBTITLE,
            12.5,
            false,
            text_justify::LEFT,
        );

        // Live RTT Ping Badge (mint <60ms, amber <140ms, coral >=140ms)
        let (ping_txt, ping_col) = if peer.is_local {
            ("LOCAL".to_string(), color_mint(1.0))
        } else if let Some(ms) = peer.ping_ms {
            let col = if ms < 60 {
                color_mint(1.0)
            } else if ms < 140 {
                color_amber(1.0)
            } else {
                color_coral(1.0)
            };
            (format!("{ms} ms"), col)
        } else {
            ("-- ms".to_string(), COLOR_TEXT_SUBTITLE)
        };
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &ping_txt,
            cx + 556.0,
            cy + 22.0,
            142.0,
            26.0,
            ping_col,
            14.5,
            true,
            text_justify::RIGHT,
        );

        // Bottom Row Action Pills: Warp (if enabled or host), plus Host-only Kick & Ban
        if !peer.is_local {
            if model.warp_enabled || model.is_host {
                if let Some(vis) = ue_ui::add_night_sky_button(
                    g,
                    world,
                    pc,
                    wt,
                    inner,
                    "warp to",
                    cx + 80.0,
                    cy + 90.0,
                    148.0,
                    38.0,
                    COLOR_SKY_BLUE,
                    COLOR_TEXT_ESPRESSO,
                    12.5,
                ) {
                    registry.register(vis.btn, CoopWidgetRole::PauseWarpToPeer(peer.peer_id));
                }
            }
            if model.is_host && !peer.is_host {
                let (mod_lbl, mod_bg, mod_fg) = if peer.is_mod {
                    ("MOD: ON", COLOR_TEXT_WARM_GOLD, COLOR_TEXT_ESPRESSO)
                } else {
                    ("MOD: OFF", COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
                };
                if let Some(vis) = ue_ui::add_night_sky_button(
                    g,
                    world,
                    pc,
                    wt,
                    inner,
                    mod_lbl,
                    cx + 312.0,
                    cy + 90.0,
                    144.0,
                    38.0,
                    mod_bg,
                    mod_fg,
                    12.5,
                ) {
                    registry.register(vis.btn, CoopWidgetRole::PauseToggleMod(peer.peer_id));
                }
                if let Some(vis) = ue_ui::add_night_sky_button(
                    g,
                    world,
                    pc,
                    wt,
                    inner,
                    "kick",
                    cx + 468.0,
                    cy + 90.0,
                    108.0,
                    38.0,
                    color_amber(0.90),
                    COLOR_TEXT_ESPRESSO,
                    12.5,
                ) {
                    registry.register(vis.btn, CoopWidgetRole::PauseKickPeer(peer.peer_id));
                }
                if let Some(vis) = ue_ui::add_night_sky_button(
                    g,
                    world,
                    pc,
                    wt,
                    inner,
                    "ban",
                    cx + 588.0,
                    cy + 90.0,
                    108.0,
                    38.0,
                    color_coral(0.92),
                    COLOR_TEXT_CREAM,
                    12.5,
                ) {
                    registry.register(vis.btn, CoopWidgetRole::PauseBanPeer(peer.peer_id));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_sandbox_tab(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    model: &CoopRenderModel,
) {
    // Banner card (Y=184..230)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        184.0,
        SAFE_WIDTH,
        46.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "Host & Moderator Sandbox (Co-op Only, Solo Saves Untouched)",
        190.0,
        193.0,
        1418.0,
        28.0,
        COLOR_TEXT_WARM_GOLD,
        14.5,
        true,
        text_justify::LEFT,
    );

    // Row 1 Left: Wallet & Town Cheer (X=166..884, Y=244..386)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        166.0,
        244.0,
        718.0,
        142.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "WALLET & TOWN CHEER",
        190.0,
        258.0,
        670.0,
        24.0,
        COLOR_TEXT_WARM_GOLD,
        14.0,
        true,
        text_justify::LEFT,
    );
    let _ = ue_ui::add_wrapped_label(
        g,
        wt,
        inner,
        "Mint coins into the shared co-op wallet or fill the active neighborhood's cheer meter.",
        190.0,
        286.0,
        670.0,
        34.0,
        COLOR_TEXT_SUBTITLE,
        11.5,
        false,
        text_justify::LEFT,
    );
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "+100 Coins",
        190.0,
        326.0,
        182.0,
        42.0,
        COLOR_TEXT_WARM_GOLD,
        COLOR_TEXT_ESPRESSO,
        13.5,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxGrantCoins(100));
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "+1,000 Coins",
        384.0,
        326.0,
        196.0,
        42.0,
        color_amber(0.95),
        COLOR_TEXT_ESPRESSO,
        13.5,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxGrantCoins(1000));
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "Fill Zone Cheer (100%)",
        592.0,
        326.0,
        268.0,
        42.0,
        color_mint(0.92),
        COLOR_TEXT_ESPRESSO,
        13.5,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxFillZoneCheer);
    }

    // Row 1 Right: Group Teleport (X=914..1632, Y=244..386)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        914.0,
        244.0,
        718.0,
        142.0,
        COLOR_TWILIGHT_CARD,
        false,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "GROUP TELEPORT",
        938.0,
        258.0,
        670.0,
        24.0,
        COLOR_TEXT_WARM_GOLD,
        14.0,
        true,
        text_justify::LEFT,
    );
    let _ = ue_ui::add_wrapped_label(
        g,
        wt,
        inner,
        "Bring every connected player directly to your current neighborhood and position.",
        938.0,
        286.0,
        670.0,
        34.0,
        COLOR_TEXT_SUBTITLE,
        11.5,
        false,
        text_justify::LEFT,
    );
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "Summon All Players",
        938.0,
        326.0,
        320.0,
        42.0,
        COLOR_SKY_BLUE,
        COLOR_TEXT_ESPRESSO,
        13.5,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxSummonAll);
    }

    // Row 2: Instant Catalog Unlocks (X=166..1632, Y=400..536)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        400.0,
        SAFE_WIDTH,
        136.0,
        COLOR_CARD_ELEVATED,
        false,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "INSTANT CATALOG UNLOCKS",
        190.0,
        414.0,
        1418.0,
        24.0,
        COLOR_TEXT_WARM_GOLD,
        14.0,
        true,
        text_justify::LEFT,
    );
    let _ = ue_ui::add_wrapped_label(
        g,
        wt,
        inner,
        "Unlock every decoration style, wardrobe outfit, or town neighborhood across the entire co-op party.",
        190.0,
        441.0,
        1418.0,
        26.0,
        COLOR_TEXT_SUBTITLE,
        11.5,
        false,
        text_justify::LEFT,
    );
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "Unlock All 66 Decorations",
        190.0,
        474.0,
        456.0,
        44.0,
        COLOR_LILAC,
        COLOR_TEXT_ESPRESSO,
        13.5,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxUnlockAllDecorations);
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "Unlock All 36 Outfits",
        671.0,
        474.0,
        456.0,
        44.0,
        COLOR_SKY_BLUE,
        COLOR_TEXT_ESPRESSO,
        13.5,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxUnlockAllOutfits);
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "Unlock All Towns",
        1152.0,
        474.0,
        456.0,
        44.0,
        color_mint(0.92),
        COLOR_TEXT_ESPRESSO,
        13.5,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxUnlockAllLocations);
    }

    // Row 3: Live Session Rules & Time of Day (X=166..1632, Y=550..818)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        550.0,
        SAFE_WIDTH,
        268.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "LIVE SANDBOX RULES (SYNCED TO ALL PLAYERS)",
        190.0,
        564.0,
        1418.0,
        24.0,
        COLOR_TEXT_WARM_GOLD,
        14.0,
        true,
        text_justify::LEFT,
    );
    let _ = ue_ui::add_wrapped_label(
        g,
        wt,
        inner,
        "Session-only rules & lighting reset cleanly when leaving co-op. Solo saves remain untouched.",
        190.0,
        591.0,
        1418.0,
        26.0,
        COLOR_TEXT_SUBTITLE,
        11.5,
        false,
        text_justify::LEFT,
    );

    let (free_lbl, free_bg, free_fg) = if model.free_shopping {
        ("Free Shopping: ON", color_mint(0.92), COLOR_TEXT_ESPRESSO)
    } else {
        ("Free Shopping: OFF", COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
    };
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        free_lbl,
        190.0,
        628.0,
        342.0,
        50.0,
        free_bg,
        free_fg,
        13.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxToggleFreeShopping);
    }

    let (unl_lbl, unl_bg, unl_fg) = if model.unlimited_lights {
        ("Unlimited Lights: ON", COLOR_TEXT_WARM_GOLD, COLOR_TEXT_ESPRESSO)
    } else {
        ("Unlimited Lights: OFF", COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
    };
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        unl_lbl,
        548.0,
        628.0,
        342.0,
        50.0,
        unl_bg,
        unl_fg,
        13.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxToggleUnlimitedLights);
    }

    let speed_lbl = format_walk_speed_label(model.move_speed_pct);
    let (spd_bg, spd_fg) = if model.move_speed_pct > lutt_protocol::MIN_MOVE_SPEED_PCT {
        (COLOR_SKY_BLUE, COLOR_TEXT_ESPRESSO)
    } else {
        (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
    };
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        &speed_lbl,
        906.0,
        628.0,
        342.0,
        50.0,
        spd_bg,
        spd_fg,
        13.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::SandboxCycleMoveSpeed);
    }

    let flight_lbl = format!("Flight: {}", model.config.flight_mode.label());
    let (flt_bg, flt_fg) = flight_mode_pill_colors(model.config.flight_mode);
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        &flight_lbl,
        1266.0,
        628.0,
        342.0,
        50.0,
        flt_bg,
        flt_fg,
        13.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::PauseCycleFlightMode);
    }

    // Subtle divider separating rules toggles from Time of Day selector
    if let Some(div) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
        ue_ui::set_border_color(g, div, COLOR_DIVIDER);
        ue_ui::set_widget_visibility(g, div, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_ui::add_child_to_canvas(g, inner, div, 190.0, 694.0, 1418.0, 1.5);
    }

    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "TIME OF DAY",
        190.0,
        708.0,
        360.0,
        24.0,
        COLOR_TEXT_WARM_GOLD,
        13.5,
        true,
        text_justify::LEFT,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "Native town sky & lighting synced to all players (Auto = zone default)",
        560.0,
        710.0,
        1048.0,
        22.0,
        COLOR_TEXT_SUBTITLE,
        11.5,
        false,
        text_justify::RIGHT,
    );

    let tod_pills: [(lutt_protocol::messages::TimeOfDayPreset, f64); 5] = [
        (lutt_protocol::messages::TimeOfDayPreset::Auto, 190.0),
        (lutt_protocol::messages::TimeOfDayPreset::Day, 478.0),
        (lutt_protocol::messages::TimeOfDayPreset::Evening, 765.0),
        (lutt_protocol::messages::TimeOfDayPreset::Night, 1052.0),
        (lutt_protocol::messages::TimeOfDayPreset::Snowy, 1340.0),
    ];
    for (preset, px) in tod_pills {
        let active = model.time_of_day == preset;
        let (bg, fg) = if active {
            (COLOR_TEXT_WARM_GOLD, COLOR_TEXT_ESPRESSO)
        } else {
            (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
        };
        if let Some(vis) = ue_ui::add_night_sky_button(
            g,
            world,
            pc,
            wt,
            inner,
            preset.label(),
            px,
            742.0,
            268.0,
            52.0,
            bg,
            fg,
            14.0,
        ) {
            registry.register(vis.btn, CoopWidgetRole::SandboxSetTimeOfDay(preset));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_readonly_setting_classification_and_titles() {
        // Guests have Host-only session settings read-only, while Player Nametags stays local.
        assert!(is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseMaxPlayersInc));
        assert!(is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseCyclePrivacy));
        assert!(is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseCycleTravelMode));
        assert!(is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseToggleWarp));
        assert!(is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseCycleSkipMode));
        assert!(is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseToggleHeadBounce));
        assert!(is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseToggleDropIn));
        assert!(!is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseToggleNametags));
        assert!(!is_guest_readonly_setting(true, false, &CoopWidgetRole::PauseCycleFlightMode));
        assert!(!is_guest_readonly_setting(true, true, &CoopWidgetRole::PauseCycleFlightMode));
        assert!(!is_guest_readonly_setting(false, false, &CoopWidgetRole::PauseCycleFlightMode));

        // Host & Solo can edit every setting.
        assert!(!is_guest_readonly_setting(true, true, &CoopWidgetRole::PauseCyclePrivacy));
        assert!(!is_guest_readonly_setting(false, false, &CoopWidgetRole::PauseCyclePrivacy));

        // Title formatting clearly tags (HOST) vs (LOCAL) for Guests and stays plain for Host.
        assert_eq!(format_setting_card_title("TRAVEL MODE", true, false), "TRAVEL MODE  (HOST)");
        assert_eq!(format_setting_card_title("PLAYER NAMETAGS", true, true), "PLAYER NAMETAGS  (LOCAL)");
        assert_eq!(format_setting_card_title("TRAVEL MODE", false, false), "TRAVEL MODE");
        assert!(verify_pause_modal_garland_safety());
    }

    #[test]
    fn pause_button_style_cache_deduplicates_periodic_refreshes() {
        let base = COLOR_SKY_BLUE;
        let shadow = darken_linear(base, 0.56);
        let text = Some(COLOR_TEXT_ESPRESSO);
        let btn_a = 0x2000_1000usize;
        let btn_b = 0x2000_2000usize;

        let mut cache = ButtonStyleCache::recorded(btn_a, "multiplayer", base, shadow, text);
        // Same button + label + colors skips periodic writes.
        assert!(!cache.mark_if_dirty(btn_a, "multiplayer", base, shadow, text));
        // Entering session updates label once.
        assert!(cache.mark_if_dirty(btn_a, "multiplayer (2/4)", base, shadow, text));
        assert!(!cache.mark_if_dirty(btn_a, "multiplayer (2/4)", base, shadow, text));
        // New peer count updates label once.
        assert!(cache.mark_if_dirty(btn_a, "multiplayer (3/4)", base, shadow, text));
        assert!(!cache.mark_if_dirty(btn_a, "multiplayer (3/4)", base, shadow, text));
        // Re-created pause menu button pointer forces re-apply.
        assert!(cache.mark_if_dirty(btn_b, "multiplayer (3/4)", base, shadow, text));
        assert!(!cache.mark_if_dirty(btn_b, "multiplayer (3/4)", base, shadow, text));
    }

    #[test]
    fn sandbox_tab_gating_demotion_clamp_mod_badges_and_garland_safety() {
        // Garland safety covers header 4-tab bar + all Sandbox cards & controls.
        assert!(verify_pause_modal_garland_safety());

        // Tab visibility: Host & Mod Guests see 4 tabs incl. SANDBOX; regular Guests see 3 only.
        let auth_tabs = visible_pause_tabs(true, 3, 4);
        assert_eq!(auth_tabs.len(), 4);
        assert_eq!(auth_tabs[3].0, PauseCoopTab::Sandbox);
        assert_eq!(auth_tabs[3].1, "SANDBOX");

        let guest_tabs = visible_pause_tabs(false, 3, 4);
        assert_eq!(guest_tabs.len(), 3);
        assert!(!guest_tabs.iter().any(|(t, _, _, _)| *t == PauseCoopTab::Sandbox));

        // Demotion / unauthorized tab clamp returns Session instead of Sandbox.
        assert_eq!(effective_pause_tab(PauseCoopTab::Sandbox, true), PauseCoopTab::Sandbox);
        assert_eq!(effective_pause_tab(PauseCoopTab::Sandbox, false), PauseCoopTab::Session);
        assert_eq!(effective_pause_tab(PauseCoopTab::Players, false), PauseCoopTab::Players);

        // Role badges on PLAYERS cards cleanly display [MOD] / [MOD • YOU].
        assert_eq!(format_player_role_tag(true, true, false), "  [HOST • YOU]");
        assert_eq!(format_player_role_tag(true, false, true), "  [HOST]");
        assert_eq!(format_player_role_tag(false, true, true), "  [MOD • YOU]");
        assert_eq!(format_player_role_tag(false, true, false), "  [YOU]");
        assert_eq!(format_player_role_tag(false, false, true), "  [MOD]");
        assert_eq!(format_player_role_tag(false, false, false), "");

        // Walk speed cycle: 100 -> 150 -> 200 -> 100.
        assert_eq!(next_move_speed_pct(100), 150);
        assert_eq!(next_move_speed_pct(150), 200);
        assert_eq!(next_move_speed_pct(200), 100);
        assert_eq!(format_walk_speed_label(100), "Walk Speed: 1.0x");
        assert_eq!(format_walk_speed_label(150), "Walk Speed: 1.5x");
        assert_eq!(format_walk_speed_label(200), "Walk Speed: 2.0x");

        // Tab parsing & widget role pause classification.
        assert_eq!(PauseCoopTab::parse("sandbox"), Some(PauseCoopTab::Sandbox));
        assert_eq!(PauseCoopTab::parse("cheats"), Some(PauseCoopTab::Sandbox));
        assert_eq!(PauseCoopTab::Sandbox.label(), "SANDBOX");
        for role in [
            CoopWidgetRole::PauseToggleMod(2),
            CoopWidgetRole::PauseCycleFlightMode,
            CoopWidgetRole::SandboxGrantCoins(100),
            CoopWidgetRole::SandboxUnlockAllDecorations,
            CoopWidgetRole::SandboxUnlockAllOutfits,
            CoopWidgetRole::SandboxUnlockAllLocations,
            CoopWidgetRole::SandboxFillZoneCheer,
            CoopWidgetRole::SandboxSummonAll,
            CoopWidgetRole::SandboxToggleFreeShopping,
            CoopWidgetRole::SandboxToggleUnlimitedLights,
            CoopWidgetRole::SandboxCycleMoveSpeed,
            CoopWidgetRole::SandboxSetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Auto),
            CoopWidgetRole::SandboxSetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Day),
            CoopWidgetRole::SandboxSetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Evening),
            CoopWidgetRole::SandboxSetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Night),
            CoopWidgetRole::SandboxSetTimeOfDay(lutt_protocol::messages::TimeOfDayPreset::Snowy),
        ] {
            assert!(role.is_pause_modal_role(), "expected pause modal role: {role:?}");
        }

        // Settings right column cards fit within Y=184..810 with zero overlap,
        // and the Starlight Flight card stays strictly within Y=244..810.
        for pair in SETTINGS_RIGHT_AUDIT_RECTS.windows(2) {
            let (_, y0, _, h0) = pair[0];
            let (_, y1, _, _) = pair[1];
            assert!(y0 + h0 <= y1, "settings right-col overlap: {y0}+{h0} > {y1}");
        }
        let (_, fl_y, _, fl_h) = SETTINGS_RIGHT_AUDIT_RECTS[3];
        assert!(fl_y >= 244.0 && fl_y + fl_h <= 810.0);
        let (_, last_y, _, last_h) = SETTINGS_RIGHT_AUDIT_RECTS[SETTINGS_RIGHT_AUDIT_RECTS.len() - 1];
        assert!(last_y + last_h <= 810.0);
        assert!(SANDBOX_TAB_AUDIT_RECTS.contains(&(1266.0, 628.0, 342.0, 50.0)));
    }
}
