//! Main Menu `"multiplayer"` button injection (`W_MainMenu_C`) & Night-Sky Constellation
//! Pre-Game Multiplayer Modal (`Home`, `Host Setup`, `Lobby`, `Join / Browse`).

use std::collections::HashMap;

use lutt_ue5::{slate_visibility, text_justify, EngineGlobals, FWeakObjectPtr, UObject};
use serde::Serialize;

use crate::boot::MOD_VERSION;
use crate::logger;
use crate::ui::hud_toasts::sanitize_display_name;
use crate::ui::registry::{
    color_amber, color_coral, color_mint, darken_linear, encode_rgba_to_png,
    format_cutscene_skip_mode, format_cutscene_skip_mode_str, format_lobby_privacy,
    format_map_display_name, generate_bean_avatar_png, is_within_garland_safe_bounds, ue_ui,
    ButtonStyleCache, CoopRenderModel, CoopUiRegistry, CoopWidgetRole, HostTransportChoice,
    MainMenuView, COLOR_CARD_ELEVATED, COLOR_DIVIDER, COLOR_INPUT_BG, COLOR_LILAC, COLOR_PILL_ACTIVE_DARK,
    COLOR_PILL_INACTIVE, COLOR_ROW_EVEN, COLOR_ROW_ODD, COLOR_SKY_BLUE, COLOR_TEXT_CREAM,
    COLOR_TEXT_ESPRESSO, COLOR_TEXT_STARLIGHT, COLOR_TEXT_SUBTITLE, COLOR_TEXT_WARM_GOLD,
    COLOR_TWILIGHT_CARD, PATH_MAT_BORDER_TEXTBG, SAFE_LEFT, SAFE_TOP, SAFE_WIDTH, SFX_CLOSE,
    SFX_OPEN,
};

#[derive(Debug, Clone, Serialize)]
pub struct MainMenuModalSnapshot {
    pub main_menu_detected: bool,
    pub main_button_injections: u64,
    pub modal_open: bool,
    pub active_view: MainMenuView,
    pub mounted_via: &'static str,
    pub join_input: String,
    pub lan_port_input: String,
    pub public_lobby_count: usize,
    pub lan_host_count: usize,
    pub slot_count: usize,
}

struct InjectedMainButton {
    btn: FWeakObjectPtr,
    ref_btn: FWeakObjectPtr,
    menu: FWeakObjectPtr,
    style_cache: ButtonStyleCache,
}

pub struct MainMenuUiState {
    pub modal_open: bool,
    pub active_view: MainMenuView,
    pub main_menu_detected: bool,
    pub main_button_injections: u64,
    pub mounted_via: &'static str,
    pub modal_root: FWeakObjectPtr,
    pub inner_canvas: FWeakObjectPtr,
    pub body_canvas: FWeakObjectPtr,
    pub join_input_box: FWeakObjectPtr,
    pub lan_port_input_box: FWeakObjectPtr,
    pub status_banner_label: FWeakObjectPtr,
    pub needs_rebuild: bool,
    injected_buttons: Vec<InjectedMainButton>,
}

impl Default for MainMenuUiState {
    fn default() -> Self {
        Self {
            modal_open: false,
            active_view: MainMenuView::Home,
            main_menu_detected: false,
            main_button_injections: 0,
            mounted_via: "none",
            modal_root: FWeakObjectPtr::INVALID,
            inner_canvas: FWeakObjectPtr::INVALID,
            body_canvas: FWeakObjectPtr::INVALID,
            join_input_box: FWeakObjectPtr::INVALID,
            lan_port_input_box: FWeakObjectPtr::INVALID,
            status_banner_label: FWeakObjectPtr::INVALID,
            needs_rebuild: false,
            injected_buttons: Vec::new(),
        }
    }
}

/// `W_MainMenu_C` widgets animated by `FadeInMainMenu` (and reversed by `CheckSleepTimer`).
pub const MAIN_MENU_ANIMATED_WIDGET_PROPS: &[&str] = &[
    "Logo",
    "Gradient",
    "button_new",
    "button_options",
    "button_quit",
    "button_continue",
];

/// Core `W_MainMenu_C` widgets that must stay visible (excludes `button_continue`, which
/// `W_MainMenu_C::Construct` intentionally collapses when `!HasStoryProgress`).
pub const MAIN_MENU_REQUIRED_VISIBLE_PROPS: &[&str] = &[
    "Logo",
    "button_new",
    "button_options",
    "button_quit",
];

/// Keeps every live `W_MainMenu_C` awake by refreshing its `LastKeyOrMouseMoveTime` via
/// native `W_MainMenu_C::MouseMoved()` (respecting `CanWake == false` during `StartOutro`).
/// When `restore_visible_immediately` is true (e.g. on modal close), also stops any active
/// `FadeInMainMenu` reverse/partial fade and snaps `RenderOpacity = 1.0` on frame 0 so the
/// Logo and navigation buttons are never missing for even a single frame after `RemoveFromParent`.
pub unsafe fn keep_main_menu_awake(g: &EngineGlobals, restore_visible_immediately: bool) {
    for menu in ue_ui::find_live_objects_by_class(g, "W_MainMenu_C") {
        // Respect `StartOutro` (`CanWake = false`) so we never fight entering the playable world.
        if ue_ui::read_bool_prop(g, menu, "CanWake") == Some(false) {
            continue;
        }
        let was_asleep = ue_ui::read_bool_prop(g, menu, "Asleep").unwrap_or(false);
        if let Some(wake_fn) = ue_ui::find_fn_on_obj(g, menu, "MouseMoved") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.call(g, menu, wake_fn);
        }

        if !restore_visible_immediately {
            continue;
        }

        let menu_dimmed = ue_ui::get_widget_render_opacity(g, menu)
            .is_some_and(|op| op < 0.99)
            || matches!(
                ue_ui::get_widget_visibility(g, menu),
                Some(slate_visibility::COLLAPSED | slate_visibility::HIDDEN)
            );
        let child_dimmed = MAIN_MENU_REQUIRED_VISIBLE_PROPS.iter().any(|prop| {
            ue_ui::read_obj_prop(g, menu, prop).is_some_and(|w| {
                ue_ui::get_widget_render_opacity(g, w).is_some_and(|op| op < 0.99)
                    || matches!(
                        ue_ui::get_widget_visibility(g, w),
                        Some(slate_visibility::COLLAPSED | slate_visibility::HIDDEN)
                    )
            })
        });

        if was_asleep || menu_dimmed || child_dimmed {
            let _ = ue_ui::write_bool_prop(g, menu, "Asleep", false);
            if let Some(anim) = ue_ui::read_obj_prop(g, menu, "FadeInMainMenu") {
                let _ = ue_ui::stop_widget_animation(g, menu, anim);
            }
            if ue_ui::get_widget_render_opacity(g, menu).is_some_and(|op| op < 0.99) {
                ue_ui::set_widget_render_opacity(g, menu, 1.0);
            }
            if matches!(
                ue_ui::get_widget_visibility(g, menu),
                Some(slate_visibility::COLLAPSED | slate_visibility::HIDDEN)
            ) {
                ue_ui::set_widget_visibility(g, menu, slate_visibility::VISIBLE);
            }
            for prop in MAIN_MENU_ANIMATED_WIDGET_PROPS {
                if let Some(w) = ue_ui::read_obj_prop(g, menu, prop) {
                    ue_ui::set_widget_render_opacity(g, w, 1.0);
                }
            }
            for prop in MAIN_MENU_REQUIRED_VISIBLE_PROPS {
                if let Some(w) = ue_ui::read_obj_prop(g, menu, prop) {
                    if matches!(
                        ue_ui::get_widget_visibility(g, w),
                        Some(slate_visibility::COLLAPSED | slate_visibility::HIDDEN)
                    ) {
                        ue_ui::set_widget_visibility(g, w, slate_visibility::VISIBLE);
                    }
                }
            }
            logger::info(
                "COOP_UI",
                &format!(
                    "main_menu_restored was_asleep={was_asleep} menu_dimmed={menu_dimmed} child_dimmed={child_dimmed}"
                ),
            );
        }
    }
}

/// Computes alternating horizontal `CanvasPanelSlot` X positions `(new_game_x, multiplayer_x, continue_x)`
/// for `W_MainMenu_C` so the injected `"multiplayer"` button preserves the vanilla playful zig-zag cadence:
/// - With `Continue`: `Continue` (RIGHT) -> `New Game` (LEFT) -> `Multiplayer` (RIGHT) -> `Options` (LEFT) -> `Quit` (RIGHT)
/// - Without `Continue`: `New Game` (LEFT) -> `Multiplayer` (RIGHT) -> `Options` (LEFT) -> `Quit` (RIGHT)
pub fn compute_main_menu_zigzag_x(
    ref_x: f64,
    opt_x: Option<f64>,
    cont_x: Option<f64>,
) -> (f64, f64, Option<f64>) {
    let left_x = match opt_x {
        Some(ox) if ox.is_finite() && (ref_x - ox).abs() >= 20.0 => ox,
        _ => ref_x - 78.0,
    };
    let mp_x = ref_x;
    let cont_final_x = cont_x.map(|cx| {
        if cx.is_finite() && (cx - left_x).abs() >= 20.0 {
            cx
        } else {
            ref_x
        }
    });
    (left_x, mp_x, cont_final_x)
}

/// Vertically aligned `CanvasPanelSlot` Y coordinates derived dynamically from live UMG
/// button spacing (`button_new` -> `button_options`) and `Logo` clearance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MainMenuVerticalLayout {
    pub step_y: f64,
    pub new_game_y: f64,
    pub multiplayer_y: f64,
    pub continue_y: Option<f64>,
    pub logo_y: Option<f64>,
}

/// Derives vertical `CanvasPanelSlot` positions from the current UMG button and logo geometry.
/// Uses the `button_new` -> `button_options` Y-gap (`opt_y - ref_y`, falling back to `1.15 * btn_h`
/// when `button_options` uses a separate anchor or is missing). When `button_continue` is visible
/// (5 buttons total), the row step tightens slightly (`<= 1.08 * btn_h`) and the logo lifts higher
/// (`0.50 * step_y`) so there is clean breathing room above `continue` without clipping the top.
pub fn compute_main_menu_vertical_layout(
    ref_y: f64,
    btn_h: f64,
    opt_y: Option<f64>,
    cont_y: Option<f64>,
    logo_pos_size: Option<(f64, f64)>,
) -> MainMenuVerticalLayout {
    let h = if btn_h.is_finite() { btn_h.max(44.0) } else { 44.0 };
    let raw_step_y = match opt_y {
        Some(oy) if oy.is_finite() && (oy - ref_y) >= h * 0.85 && (oy - ref_y) <= h * 2.5 => {
            oy - ref_y
        }
        _ => h * 1.15,
    };
    let has_continue = cont_y.is_some_and(f64::is_finite);
    let step_y = if has_continue {
        raw_step_y.min(h * 1.08)
    } else {
        raw_step_y
    };
    let new_game_y = ref_y - step_y;
    let multiplayer_y = ref_y;
    let continue_y = cont_y.filter(|cy| cy.is_finite()).map(|cy| cy - step_y);
    let top_btn_y = continue_y.map_or(new_game_y, |cy| cy.min(new_game_y));
    let desired_clearance = (step_y - h).max(h * 0.25);
    let default_logo_ratio = if has_continue { 0.50 } else { 0.30 };
    let logo_y = logo_pos_size
        .filter(|(ly, lh)| ly.is_finite() && lh.is_finite())
        .map(|(ly, lh)| {
            // UE5 CanvasPanelSlot Y is anchor-relative (often negative on percentage-anchored
            // widgets like `W_MainMenu_C::Logo`), so never clamp against top-left `0`.
            // When the logo shares coordinate space with `top_btn_y` and would crowd it, lift by
            // the overlap + clearance; otherwise lift by 50% of `step_y` for 5 buttons or 30% for 4.
            let logo_bottom = ly + lh.max(0.0);
            let overlap = (logo_bottom + desired_clearance) - top_btn_y;
            let same_space = (top_btn_y - ly).abs() <= lh.max(step_y) * 4.0;
            let shift = if same_space && lh > 1.0 && overlap > 0.0 && overlap <= step_y * 1.5 {
                overlap.min(step_y)
            } else {
                step_y * default_logo_ratio
            };
            ly - shift
        });
    MainMenuVerticalLayout {
        step_y,
        new_game_y,
        multiplayer_y,
        continue_y,
        logo_y,
    }
}

/// Returns the minimum valid finite opacity across sampled main-menu widgets, clamped to `0.0..=1.0`.
pub fn effective_main_menu_opacity(opacities: &[Option<f32>]) -> Option<f32> {
    opacities
        .iter()
        .filter_map(|&op| op)
        .filter(|op| op.is_finite())
        .map(|op| op.clamp(0.0, 1.0))
        .reduce(f32::min)
}

/// Computes Slate visibility for an injected `"multiplayer"` button from `ref_btn` visibility,
/// the effective faded opacity, and `W_MainMenu_C::CanWake`.
pub fn effective_main_menu_visibility(
    ref_vis: Option<u8>,
    opacity: f32,
    can_wake: bool,
) -> u8 {
    if !opacity.is_finite() || opacity <= 0.01 {
        return slate_visibility::COLLAPSED;
    }
    if matches!(
        ref_vis,
        Some(slate_visibility::COLLAPSED | slate_visibility::HIDDEN)
    ) {
        return ref_vis.unwrap_or(slate_visibility::COLLAPSED);
    }
    if !can_wake || opacity < 0.95 {
        return slate_visibility::HIT_TEST_INVISIBLE;
    }
    slate_visibility::VISIBLE
}

impl MainMenuUiState {
    pub fn has_injected_buttons(&self) -> bool {
        !self.injected_buttons.is_empty()
    }

    /// Mirror live `W_MainMenu_C` fade opacity, visibility, and `CanWake` hit-test lock onto
    /// every injected `"multiplayer"` button.
    unsafe fn sync_single_button(
        g: &EngineGlobals,
        btn: *mut UObject,
        ref_btn: Option<*mut UObject>,
        menu: Option<*mut UObject>,
    ) {
        let ref_live = ref_btn.filter(|&w| !w.is_null() && !(*w).is_being_destroyed());
        let menu_live = menu.filter(|&w| !w.is_null() && !(*w).is_being_destroyed());
        let opt_live = menu_live
            .and_then(|m| ue_ui::read_obj_prop(g, m, "button_options"))
            .filter(|&w| !w.is_null() && !(*w).is_being_destroyed());
        let logo_live = menu_live
            .and_then(|m| ue_ui::read_obj_prop(g, m, "Logo"))
            .filter(|&w| !w.is_null() && !(*w).is_being_destroyed());

        let opacities = [
            ref_live.and_then(|w| ue_ui::get_widget_render_opacity(g, w)),
            menu_live.and_then(|w| ue_ui::get_widget_render_opacity(g, w)),
            opt_live.and_then(|w| ue_ui::get_widget_render_opacity(g, w)),
            logo_live.and_then(|w| ue_ui::get_widget_render_opacity(g, w)),
        ];
        let eff_opacity = effective_main_menu_opacity(&opacities);
        let ref_vis = ref_live.and_then(|w| ue_ui::get_widget_visibility(g, w));
        let can_wake = menu_live
            .and_then(|m| ue_ui::read_bool_prop(g, m, "CanWake"))
            .unwrap_or(true);

        if let Some(op) = eff_opacity {
            ue_ui::set_widget_render_opacity(g, btn, op);
            let vis = effective_main_menu_visibility(ref_vis, op, can_wake);
            ue_ui::set_widget_visibility(g, btn, vis);
        } else if ref_vis.is_some() || !can_wake {
            let vis = effective_main_menu_visibility(ref_vis, 1.0, can_wake);
            ue_ui::set_widget_visibility(g, btn, vis);
        }
    }

    /// Mirror `W_MainMenu_C` opacity, visibility, and `CanWake` state onto all injected `"multiplayer"` buttons.
    pub unsafe fn sync_injected_buttons(&mut self, g: &EngineGlobals) {
        self.injected_buttons.retain_mut(|entry| {
            let Some(btn) = ue_ui::resolve_weak(g, entry.btn) else {
                entry.style_cache.reset();
                return false;
            };
            if (*btn).is_being_destroyed() {
                entry.style_cache.reset();
                return false;
            }
            let ref_live = ue_ui::resolve_weak(g, entry.ref_btn)
                .filter(|&w| !(*w).is_being_destroyed());
            let menu_live = ue_ui::resolve_weak(g, entry.menu)
                .filter(|&w| !(*w).is_being_destroyed());
            let menu_lost = !entry.menu.is_explicitly_null() && menu_live.is_none();
            if menu_lost || (ref_live.is_none() && menu_live.is_none()) {
                ue_ui::set_widget_render_opacity(g, btn, 0.0);
                ue_ui::set_widget_visibility(g, btn, slate_visibility::COLLAPSED);
                entry.style_cache.reset();
                return false;
            }
            let base = COLOR_SKY_BLUE;
            let shadow = darken_linear(base, 0.56);
            if entry.style_cache.mark_if_dirty(
                btn as usize,
                "multiplayer",
                base,
                shadow,
                Some(COLOR_TEXT_ESPRESSO),
            ) {
                let _ = ue_ui::set_button_label(g, btn, "multiplayer", Some(COLOR_TEXT_ESPRESSO));
                ue_ui::set_button_colors(g, btn, base, shadow);
            }
            Self::sync_single_button(g, btn, ref_live, menu_live);
            true
        });
    }

    /// Detect `W_MainMenu_C`, inject `"multiplayer"` button matching LUTT lowercase tone with
    /// vertical spacing derived dynamically from live UMG button & logo geometry, and mirror
    /// `button_new`'s `RenderOpacity` / `Visibility` per tick.
    pub unsafe fn try_inject_main_menu(
        &mut self,
        g: &EngineGlobals,
        registry: &mut CoopUiRegistry,
    ) {
        if crate::sync::is_local_loading_screen() {
            return;
        }
        self.sync_injected_buttons(g);

        let menus = ue_ui::find_live_objects_by_class(g, "W_MainMenu_C");
        self.main_menu_detected = !menus.is_empty();
        let Some(world) = ue_ui::get_live_gworld(g) else { return };
        let Some(pc) = ue_ui::get_primary_player_controller(g, world) else { return };

        for menu in menus {
            let menu_weak = ue_ui::make_weak(g, menu);
            if menu_weak.is_explicitly_null() || registry.injected_main_menus.contains(&menu_weak) {
                continue;
            }
            let new_btn_prop = ue_ui::read_obj_prop(g, menu, "button_new");
            let cont_btn_prop = ue_ui::read_obj_prop(g, menu, "button_continue");
            let opt_btn_prop = ue_ui::read_obj_prop(g, menu, "button_options");
            let Some(ref_btn) = new_btn_prop.or(cont_btn_prop) else {
                continue;
            };
            let ref_is_button_new = new_btn_prop.is_some();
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

            let mut applied_mp_angle = false;
            let added = if let Some((ref_slot, ref_pos, ref_sz)) =
                ue_ui::get_canvas_slot_pos_size(g, ref_btn)
            {
                let h = ref_sz.y.max(44.0);
                let w = ref_sz.x.max(220.0);
                let opt_slot_info = opt_btn_prop
                    .and_then(|b| ue_ui::get_canvas_slot_pos_size(g, b));
                let opt_x = opt_slot_info.map(|(_, p, _)| p.x);
                let opt_y = opt_slot_info.map(|(_, p, _)| p.y);
                let cont_slot_info = cont_btn_prop
                    .filter(|&b| b != ref_btn)
                    .and_then(|b| ue_ui::get_canvas_slot_pos_size(g, b));
                let cont_visible = cont_btn_prop
                    .filter(|&b| b != ref_btn)
                    .and_then(|b| ue_ui::get_widget_visibility(g, b))
                    .map_or(true, |vis| vis != 1 && vis != 2);
                let cont_x = cont_slot_info.map(|(_, p, _)| p.x);
                let cont_y = cont_slot_info.map(|(_, p, _)| p.y);
                let cont_y_for_layout = if cont_visible { cont_y } else { None };
                let logo_slot_info = ue_ui::read_obj_prop(g, menu, "Logo")
                    .and_then(|logo| ue_ui::get_canvas_slot_pos_size(g, logo));
                let (new_game_x, mp_x, cont_final_x) =
                    compute_main_menu_zigzag_x(ref_pos.x, opt_x, cont_x);
                let vert = compute_main_menu_vertical_layout(
                    ref_pos.y,
                    h,
                    opt_y,
                    cont_y_for_layout,
                    logo_slot_info.map(|(_, lp, lsz)| (lp.y, lsz.y)),
                );

                // Shift `button_new` LEFT & up by one live row step to open a zig-zagged slot
                // while keeping `button_continue` RIGHT.
                let ref_target_x = if ref_is_button_new { new_game_x } else { ref_pos.x };
                ue_ui::set_canvas_slot_pos_size(
                    g,
                    ref_slot,
                    ref_target_x,
                    vert.new_game_y,
                    w,
                    h,
                );
                if ref_is_button_new {
                    let _ = ue_ui::set_widget_render_transform_angle(g, ref_btn, -1.5);
                }
                if let Some((cs, cp, csz)) = cont_slot_info {
                    ue_ui::set_canvas_slot_pos_size(
                        g,
                        cs,
                        cont_final_x.unwrap_or(cp.x),
                        vert.continue_y.unwrap_or(cp.y - vert.step_y),
                        csz.x,
                        csz.y,
                    );
                }
                if let (Some((ls, lp, lsz)), Some(target_logo_y)) = (logo_slot_info, vert.logo_y) {
                    ue_ui::set_canvas_slot_pos_size(
                        g,
                        ls,
                        lp.x,
                        target_logo_y,
                        lsz.x,
                        lsz.y,
                    );
                }
                let ok = ue_ui::add_child_to_canvas_matching_slot(
                    g,
                    parent_panel,
                    new_btn,
                    ref_slot,
                    mp_x,
                    vert.multiplayer_y,
                    w,
                    h,
                )
                .is_some();
                if ok {
                    applied_mp_angle = ue_ui::set_widget_render_transform_angle(g, new_btn, 1.5);
                }
                ok
            } else {
                ue_ui::add_child_to_panel(g, parent_panel, new_btn).is_some()
            };
            let _ = applied_mp_angle;

            if added {
                let base = COLOR_SKY_BLUE;
                let shadow = darken_linear(base, 0.56);
                let _ = ue_ui::set_button_label(g, new_btn, "multiplayer", Some(COLOR_TEXT_ESPRESSO));
                ue_ui::set_button_colors(g, new_btn, base, shadow);
                Self::sync_single_button(g, new_btn, Some(ref_btn), Some(menu));
                let btn_weak = ue_ui::make_weak(g, new_btn);
                let ref_weak = ue_ui::make_weak(g, ref_btn);
                registry.register(btn_weak, CoopWidgetRole::MainMenuMultiplayerButton);
                registry.injected_main_menus.push(menu_weak);
                self.injected_buttons.push(InjectedMainButton {
                    btn: btn_weak,
                    ref_btn: ref_weak,
                    menu: menu_weak,
                    style_cache: ButtonStyleCache::recorded(
                        new_btn as usize,
                        "multiplayer",
                        base,
                        shadow,
                        Some(COLOR_TEXT_ESPRESSO),
                    ),
                });
                self.main_button_injections = self.main_button_injections.saturating_add(1);
                logger::info(
                    "COOP_UI",
                    &format!(
                        "main_menu_multiplayer_button_injected count={}",
                        self.main_button_injections
                    ),
                );
            }
        }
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

        // Keep `W_MainMenu_C` awake while our Co-op overlay is open so its 5s `CheckSleepTimer`
        // never fades out Logo/buttons or hides the mouse cursor underneath our modal.
        keep_main_menu_awake(g, false);

        let existing_modal = ue_ui::resolve_weak(g, self.modal_root);
        let first_mount = existing_modal.is_none();

        let (modal, wt, inner) = if let Some(m) = existing_modal {
            let Some(wt) = ue_ui::read_obj_prop(g, m, "WidgetTree") else {
                self.unmount(g, registry);
                return;
            };
            let Some(inner) = ue_ui::resolve_weak(g, self.inner_canvas) else {
                self.unmount(g, registry);
                return;
            };
            ue_ui::clear_panel_children(g, inner);
            registry.clear_main_modal_entries();
            (m, wt, inner)
        } else {
            registry.clear_main_modal_entries();
            let Some((m, wt, inner)) = ue_ui::mount_night_sky_shell(g, world, pc, textures, 102)
            else {
                self.mounted_via = "create_failed_state_only";
                self.modal_open = true;
                return;
            };
            self.modal_root = ue_ui::make_weak(g, m);
            self.inner_canvas = ue_ui::make_weak(g, inner);
            self.mounted_via = "UUserWidget::AddToViewport(102)";
            (m, wt, inner)
        };
        let _ = modal;
        self.join_input_box = FWeakObjectPtr::INVALID;
        self.lan_port_input_box = FWeakObjectPtr::INVALID;

        build_main_menu_contents(
            g,
            world,
            pc,
            wt,
            inner,
            self.active_view,
            registry,
            textures,
            model,
            &mut self.join_input_box,
            &mut self.lan_port_input_box,
            &mut self.status_banner_label,
        );

        self.modal_open = true;
        self.needs_rebuild = false;
        if first_mount {
            ue_ui::play_wwise_sfx(g, world, SFX_OPEN);
            logger::info(
                "COOP_UI",
                &format!(
                    "main_coop_modal_opened view={:?} via={}",
                    self.active_view, self.mounted_via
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
            logger::info("COOP_UI", "main_coop_modal_closed via=RemoveFromParent");
        }
        registry.clear_main_modal_entries();
        self.modal_root = FWeakObjectPtr::INVALID;
        self.inner_canvas = FWeakObjectPtr::INVALID;
        self.body_canvas = FWeakObjectPtr::INVALID;
        self.join_input_box = FWeakObjectPtr::INVALID;
        self.lan_port_input_box = FWeakObjectPtr::INVALID;
        self.status_banner_label = FWeakObjectPtr::INVALID;
        self.modal_open = false;
        self.needs_rebuild = false;
        keep_main_menu_awake(g, true);
        self.sync_injected_buttons(g);
    }

    pub unsafe fn read_live_join_input(&self, g: &EngineGlobals) -> Option<String> {
        let box_w = ue_ui::resolve_weak(g, self.join_input_box)?;
        ue_ui::get_editable_text_box_text(g, box_w)
    }

    pub unsafe fn read_live_lan_port_input(&self, g: &EngineGlobals) -> Option<String> {
        let box_w = ue_ui::resolve_weak(g, self.lan_port_input_box)?;
        ue_ui::get_editable_text_box_text(g, box_w)
    }

    pub fn snapshot(&self, model: &CoopRenderModel) -> MainMenuModalSnapshot {
        MainMenuModalSnapshot {
            main_menu_detected: self.main_menu_detected,
            main_button_injections: self.main_button_injections,
            modal_open: self.modal_open,
            active_view: self.active_view,
            mounted_via: self.mounted_via,
            join_input: model.join_input.clone(),
            lan_port_input: model.lan_port_input.clone(),
            public_lobby_count: model.public_lobbies.len(),
            lan_host_count: model.lan_hosts.len(),
            slot_count: model.slots.len(),
        }
    }
}

/// Garland-safe bounding boxes audited by unit tests to ensure zero overlap with Night-Sky garlands.
pub const MAIN_MENU_AUDIT_RECTS: &[(f64, f64, f64, f64)] = &[
    (172.0, 126.0, 220.0, 34.0),  // Header title
    (400.0, 122.0, 566.0, 38.0),  // 4 view tabs
    (1544.0, 122.0, 84.0, 38.0),  // Close pill
    (166.0, 184.0, 1466.0, 636.0), // Body container
    (166.0, 842.0, 1466.0, 44.0), // Footer status banner
];

pub fn verify_main_menu_garland_safety() -> bool {
    MAIN_MENU_AUDIT_RECTS
        .iter()
        .all(|&(x, y, w, h)| is_within_garland_safe_bounds(x, y, w, h))
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_main_menu_contents(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    view: MainMenuView,
    registry: &mut CoopUiRegistry,
    textures: &mut HashMap<String, FWeakObjectPtr>,
    model: &CoopRenderModel,
    join_input_box: &mut FWeakObjectPtr,
    lan_port_input_box: &mut FWeakObjectPtr,
    status_banner_label: &mut FWeakObjectPtr,
) {
    // --- Header Bar (Y = 122..160, strictly inside Night-Sky garland-safe bounds) ---
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "MULTIPLAYER",
        172.0,
        126.0,
        220.0,
        34.0,
        COLOR_TEXT_WARM_GOLD,
        20.0,
        true,
        text_justify::LEFT,
    );

    let tabs: [(MainMenuView, f64, f64); 4] = [
        (MainMenuView::Home, 400.0, 116.0),
        (MainMenuView::HostSetup, 524.0, 144.0),
        (MainMenuView::Lobby, 676.0, 116.0),
        (MainMenuView::JoinBrowse, 800.0, 166.0),
    ];
    for (tab, tx, tw) in tabs {
        let active = tab == view;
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
            tab.label(),
            tx,
            SAFE_TOP,
            tw,
            38.0,
            fill,
            tcol,
            13.0,
        ) {
            registry.register(vis.btn, CoopWidgetRole::MainTab(tab));
            if active {
                ue_ui::add_active_tab_accent(g, wt, inner, tx, SAFE_TOP, tw, 38.0);
            }
        }
    }

    let ident_text = if model.steam_bound {
        format!("signed in as {}", model.steam_persona)
    } else {
        "offline — lan / direct ip mode".to_string()
    };
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &ident_text,
        980.0,
        129.0,
        546.0,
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
        registry.register(vis.btn, CoopWidgetRole::MainClose);
    }

    // Warm-gold hairline divider
    if let Some(div) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
        ue_ui::set_border_color(g, div, COLOR_DIVIDER);
        ue_ui::set_widget_visibility(g, div, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_ui::add_child_to_canvas(g, inner, div, SAFE_LEFT, 168.0, SAFE_WIDTH, 1.5);
    }

    match view {
        MainMenuView::Home => build_home_view(g, world, pc, wt, inner, registry, model),
        MainMenuView::HostSetup => {
            build_host_setup_view(g, world, pc, wt, inner, registry, model, lan_port_input_box)
        }
        MainMenuView::Lobby => build_lobby_view(g, world, pc, wt, inner, registry, textures, model),
        MainMenuView::JoinBrowse => {
            build_join_browse_view(g, world, pc, wt, inner, registry, model, join_input_box)
        }
    }

    // --- Footer Status Banner (Y = 842..886) ---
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
unsafe fn build_home_view(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    model: &CoopRenderModel,
) {
    // Top welcome & readiness card
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        184.0,
        SAFE_WIDTH,
        146.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "COZY 2-8 PLAYER CO-OP TOWN",
        190.0,
        198.0,
        760.0,
        30.0,
        COLOR_TEXT_WARM_GOLD,
        18.0,
        true,
        text_justify::LEFT,
    );
    ue_ui::add_version_badge(
        g,
        wt,
        inner,
        1504.0,
        198.0,
        104.0,
        28.0,
        &format!("v{MOD_VERSION}"),
    );
    let summary = format!(
        "Transport: {}   •   Steam Relay: {}   •   Co-op Save Slots: {}   •   Max Players: {}",
        model.active_transport_label,
        model.relay_status,
        model.slots.len(),
        model.config.max_players
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &summary,
        190.0,
        236.0,
        1418.0,
        26.0,
        COLOR_TEXT_STARLIGHT,
        14.0,
        false,
        text_justify::LEFT,
    );
    let iso_note = "Solo saves stay 100% read-only & protected — Co-op worlds live separately in SaveGames/Coop/";
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        iso_note,
        190.0,
        274.0,
        1418.0,
        24.0,
        COLOR_TEXT_SUBTITLE,
        13.0,
        false,
        text_justify::LEFT,
    );

    // 4 Cozy Action Cards (2x2)
    let cards: [(&str, &str, f64, f64, lutt_ue5::FLinearColor, CoopWidgetRole); 4] = [
        (
            "host game",
            "Create or clone a co-op town save, invite Steam friends, or host on LAN (2-8 players).",
            166.0,
            352.0,
            color_mint(0.92),
            CoopWidgetRole::MainTab(MainMenuView::HostSetup),
        ),
        (
            "join by code / ip",
            "Enter a 6-char room code or Direct IP (host:27777) to hop straight into a friend's town.",
            914.0,
            352.0,
            COLOR_SKY_BLUE,
            CoopWidgetRole::MainTab(MainMenuView::JoinBrowse),
        ),
        (
            "browse public lobbies",
            "Discover open Steam lobbies and zero-config UDP:27778 LAN towns nearby.",
            166.0,
            542.0,
            COLOR_LILAC,
            CoopWidgetRole::MainRefreshLobbies,
        ),
        (
            "co-op settings",
            "Configure Max Players, Travel Mode, Cutscene Vote-to-Skip, Head Bounce & Nametags.",
            914.0,
            542.0,
            color_amber(0.92),
            CoopWidgetRole::MainOpenCoopSettings,
        ),
    ];

    for (title, desc, cx, cy, accent, role) in cards {
        ue_ui::add_night_sky_card(g, wt, inner, cx, cy, 718.0, 168.0, COLOR_CARD_ELEVATED, true);
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            desc,
            cx + 24.0,
            cy + 94.0,
            670.0,
            56.0,
            COLOR_TEXT_SUBTITLE,
            13.0,
            false,
            text_justify::LEFT,
        );
        if let Some(vis) = ue_ui::add_night_sky_button(
            g,
            world,
            pc,
            wt,
            inner,
            title,
            cx + 24.0,
            cy + 24.0,
            320.0,
            54.0,
            accent,
            COLOR_TEXT_ESPRESSO,
            16.5,
        ) {
            registry.register(vis.btn, role);
        }
    }

    // Bottom quick status card
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        732.0,
        SAFE_WIDTH,
        88.0,
        COLOR_TWILIGHT_CARD,
        false,
    );
    let session_hint = if model.in_session {
        format!(
            "Active session: {}  •  Room Code: {}  •  Players: {}/{}",
            model.active_transport_label,
            model.active_join_code.as_deref().unwrap_or("LAN"),
            model.roster.len().max(1),
            model.config.max_players
        )
    } else {
        "Not currently in a multiplayer lobby — select Host Game or Join to begin.".to_string()
    };
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &session_hint,
        190.0,
        762.0,
        1418.0,
        28.0,
        COLOR_TEXT_WARM_GOLD,
        14.5,
        true,
        text_justify::LEFT,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_host_setup_view(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    model: &CoopRenderModel,
    lan_port_input_box: &mut FWeakObjectPtr,
) {
    // Left Card: Co-op Save Slots (isolated SaveGames/Coop/coop_catalog.json)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        184.0,
        760.0,
        636.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "CO-OP SAVE SLOTS (ISOLATED)",
        186.0,
        196.0,
        460.0,
        26.0,
        COLOR_TEXT_WARM_GOLD,
        15.0,
        true,
        text_justify::LEFT,
    );

    // Slot toolbar: New Fresh / Clone Solo / Delete Selected
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "+ new fresh slot",
        186.0,
        232.0,
        220.0,
        40.0,
        color_mint(0.90),
        COLOR_TEXT_ESPRESSO,
        13.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainCreateSlot);
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "clone solo save",
        418.0,
        232.0,
        220.0,
        40.0,
        COLOR_SKY_BLUE,
        COLOR_TEXT_ESPRESSO,
        13.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainCloneSoloSlot);
    }
    if let Some(sel_id) = model.selected_slot_id.clone() {
        if let Some(vis) = ue_ui::add_night_sky_button(
            g,
            world,
            pc,
            wt,
            inner,
            "delete selected",
            650.0,
            232.0,
            254.0,
            40.0,
            color_coral(0.88),
            COLOR_TEXT_CREAM,
            13.0,
        ) {
            registry.register(vis.btn, CoopWidgetRole::MainDeleteSlot(sel_id));
        }
    }

    if model.slots.is_empty() {
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            "No co-op slots yet — click '+ new fresh slot' or 'clone solo save' (solo saves stay untouched!).",
            188.0,
            310.0,
            716.0,
            56.0,
            COLOR_TEXT_SUBTITLE,
            14.0,
            false,
            text_justify::LEFT,
        );
    } else {
        for (i, slot) in model.slots.iter().take(6).enumerate() {
            let ry = 288.0 + (i as f64) * 84.0;
            let selected = model.selected_slot_id.as_deref() == Some(slot.campaign_id.as_str());
            let bg = if selected {
                COLOR_PILL_ACTIVE_DARK
            } else if i % 2 == 0 {
                COLOR_ROW_EVEN
            } else {
                COLOR_ROW_ODD
            };
            ue_ui::add_night_sky_card(g, wt, inner, 186.0, ry, 718.0, 74.0, bg, selected);

            let badge = if slot.cloned_from_solo { " [SOLO CLONE]" } else { "" };
            let title_str = format!("{}{}", slot.display_name, badge);
            let _ = ue_ui::add_label(
                g,
                wt,
                inner,
                &title_str,
                204.0,
                ry + 10.0,
                470.0,
                26.0,
                if selected { COLOR_TEXT_WARM_GOLD } else { COLOR_TEXT_STARLIGHT },
                14.5,
                true,
                text_justify::LEFT,
            );
            let zone_lbl = if slot.current_location.is_empty() {
                "Fresh Town".to_string()
            } else {
                let loc_word = if slot.unlocked_locations_count == 1 {
                    "location"
                } else {
                    "locations"
                };
                format!(
                    "{}  •  {} {loc_word}",
                    format_map_display_name(&slot.current_location),
                    slot.unlocked_locations_count
                )
            };
            let _ = ue_ui::add_label(
                g,
                wt,
                inner,
                &zone_lbl,
                204.0,
                ry + 40.0,
                470.0,
                22.0,
                COLOR_TEXT_SUBTITLE,
                12.0,
                false,
                text_justify::LEFT,
            );

            let btn_lbl = if selected { "SELECTED" } else { "select" };
            let (bfill, btcol) = if selected {
                (color_mint(0.92), COLOR_TEXT_ESPRESSO)
            } else {
                (COLOR_PILL_INACTIVE, COLOR_TEXT_STARLIGHT)
            };
            if let Some(vis) = ue_ui::add_night_sky_button(
                g,
                world,
                pc,
                wt,
                inner,
                btn_lbl,
                716.0,
                ry + 17.0,
                168.0,
                40.0,
                bfill,
                btcol,
                12.5,
            ) {
                registry.register(vis.btn, CoopWidgetRole::MainSelectSlot(slot.campaign_id.clone()));
            }
        }
    }

    // Right Card: Host Lobby Options
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        946.0,
        184.0,
        686.0,
        636.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "HOST LOBBY SETTINGS",
        970.0,
        196.0,
        460.0,
        26.0,
        COLOR_TEXT_WARM_GOLD,
        15.0,
        true,
        text_justify::LEFT,
    );

    let opts: [(&str, String, CoopWidgetRole); 4] = [
        (
            "MAX PLAYERS (2-8)",
            format!("{} Players", model.config.max_players),
            CoopWidgetRole::MainCycleMaxPlayers,
        ),
        (
            "LOBBY PRIVACY",
            format_lobby_privacy(model.config.lobby_privacy).to_string(),
            CoopWidgetRole::MainCyclePrivacy,
        ),
        (
            "CUTSCENE VOTE-TO-SKIP",
            format_cutscene_skip_mode(model.config.cutscene_skip_mode).to_string(),
            CoopWidgetRole::MainCycleSkipMode,
        ),
        (
            "TRANSPORT MODE",
            model.host_transport.label().to_string(),
            CoopWidgetRole::MainCycleTransport,
        ),
    ];

    for (i, (lbl, val, role)) in opts.into_iter().enumerate() {
        let oy = 242.0 + (i as f64) * 96.0;
        ue_ui::add_night_sky_card(g, wt, inner, 970.0, oy, 638.0, 82.0, COLOR_CARD_ELEVATED, false);
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            lbl,
            990.0,
            oy + 27.0,
            330.0,
            28.0,
            COLOR_TEXT_STARLIGHT,
            13.5,
            true,
            text_justify::LEFT,
        );
        if let Some(vis) = ue_ui::add_night_sky_button(
            g,
            world,
            pc,
            wt,
            inner,
            &val,
            1334.0,
            oy + 19.0,
            254.0,
            44.0,
            COLOR_PILL_ACTIVE_DARK,
            COLOR_TEXT_WARM_GOLD,
            13.5,
        ) {
            registry.register(vis.btn, role);
        }
    }

    // Row 4: LAN Port (UDP) input, kept above the create lobby button.
    let port_y = 626.0;
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        970.0,
        port_y,
        638.0,
        82.0,
        COLOR_CARD_ELEVATED,
        false,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "LAN PORT (UDP)",
        990.0,
        640.0,
        330.0,
        26.0,
        COLOR_TEXT_STARLIGHT,
        13.5,
        true,
        text_justify::LEFT,
    );
    let (port_hint, port_hint_col) = if model.host_transport == HostTransportChoice::LanDirectIp {
        ("Active host port (1-65535)", COLOR_TEXT_WARM_GOLD)
    } else {
        ("Used in LAN / Direct IP mode", COLOR_TEXT_SUBTITLE)
    };
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        port_hint,
        990.0,
        668.0,
        330.0,
        20.0,
        port_hint_col,
        11.0,
        false,
        text_justify::LEFT,
    );
    if let Some(box_bg) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
        ue_ui::set_border_material(g, box_bg, PATH_MAT_BORDER_TEXTBG);
        ue_ui::set_border_color(g, box_bg, COLOR_INPUT_BG);
        ue_ui::set_widget_visibility(g, box_bg, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_ui::add_child_to_canvas(g, inner, box_bg, 1334.0, 643.0, 254.0, 48.0);
    }
    if let Some(etb) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.EditableTextBox") {
        ue_ui::style_editable_text_box(
            g,
            etb,
            COLOR_INPUT_BG,
            COLOR_TEXT_STARLIGHT,
            "27777",
        );
        let _ = ue_ui::add_child_to_canvas(g, inner, etb, 1346.0, 649.0, 230.0, 36.0);
        let _ = ue_ui::set_editable_text_box_foreground_color(g, etb, COLOR_TEXT_STARLIGHT);
        if !model.lan_port_input.is_empty() {
            let _ = ue_ui::set_editable_text_box_text(g, etb, &model.lan_port_input);
        }
        let w = ue_ui::make_weak(g, etb);
        registry.register(w, CoopWidgetRole::MainLanPortInput);
        *lan_port_input_box = w;
    }

    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "create lobby",
        970.0,
        724.0,
        638.0,
        68.0,
        color_mint(0.95),
        COLOR_TEXT_ESPRESSO,
        18.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainCreateLobby);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_lobby_view(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    textures: &mut HashMap<String, FWeakObjectPtr>,
    model: &CoopRenderModel,
) {
    // Top Join Code & Invite Banner (Y=184..298)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        184.0,
        SAFE_WIDTH,
        114.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let code_text = if let Some(ref code) = model.active_join_code {
        format!("ROOM CODE:  {code}")
    } else if let Some(ref ep) = model.active_lan_endpoint {
        format!("LAN ADDRESS:  {ep}")
    } else {
        "ROOM CODE:  NOT HOSTING YET".to_string()
    };
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &code_text,
        190.0,
        200.0,
        660.0,
        40.0,
        COLOR_TEXT_WARM_GOLD,
        23.0,
        true,
        text_justify::LEFT,
    );
    let slot_note = format!(
        "Transport: {}   •   Save Slot: {}   •   Cutscene Skip: {}",
        model.active_transport_label,
        model
            .active_or_selected_slot_display_name()
            .unwrap_or("Auto Co-op Slot"),
        format_cutscene_skip_mode(model.config.cutscene_skip_mode)
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &slot_note,
        190.0,
        252.0,
        680.0,
        26.0,
        COLOR_TEXT_SUBTITLE,
        13.0,
        false,
        text_justify::LEFT,
    );

    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "copy code",
        890.0,
        216.0,
        180.0,
        48.0,
        COLOR_SKY_BLUE,
        COLOR_TEXT_ESPRESSO,
        14.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainCopyCode);
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "invite steam friends",
        1086.0,
        216.0,
        260.0,
        48.0,
        COLOR_LILAC,
        COLOR_TEXT_ESPRESSO,
        14.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainInviteSteamFriend);
    }
    let badge_lbl = if model.is_host { "ROLE: HOST" } else if model.in_session { "ROLE: GUEST" } else { "IDLE" };
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        badge_lbl,
        1364.0,
        226.0,
        244.0,
        28.0,
        COLOR_TEXT_WARM_GOLD,
        14.0,
        true,
        text_justify::RIGHT,
    );

    // 2..8 Player Roster Card (Y=314..734)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        314.0,
        SAFE_WIDTH,
        420.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let roster_hdr = format!(
        "LOBBY PLAYERS  ({} / {})",
        model.roster.len(),
        model.config.max_players
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &roster_hdr,
        190.0,
        326.0,
        460.0,
        26.0,
        COLOR_TEXT_WARM_GOLD,
        14.5,
        true,
        text_justify::LEFT,
    );

    for (i, peer) in model.roster.iter().take(8).enumerate() {
        let col = i / 4;
        let row = i % 4;
        let cx = 186.0 + (col as f64) * 722.0;
        let cy = 364.0 + (row as f64) * 88.0;
        let bg = if row % 2 == 0 { COLOR_ROW_EVEN } else { COLOR_ROW_ODD };
        ue_ui::add_night_sky_card(g, wt, inner, cx, cy, 704.0, 78.0, bg, peer.is_host);

        // 32x32 Steam Avatar or Cozy Bean Silhouette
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
            let _ = ue_ui::add_child_to_canvas(g, inner, av_img, cx + 16.0, cy + 19.0, 40.0, 40.0);
        }

        let tag = match (peer.is_host, peer.is_local) {
            (true, true) => " [HOST • YOU]",
            (true, false) => " [HOST]",
            (false, true) => " [YOU]",
            (false, false) => "",
        };
        let clean_name = sanitize_display_name(&peer.display_name, 24);
        let shown_name = if clean_name.is_empty() {
            "Player"
        } else {
            clean_name.as_str()
        };
        let name_str = format!("{shown_name}{tag}");
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &name_str,
            cx + 70.0,
            cy + 12.0,
            390.0,
            26.0,
            if peer.is_host { COLOR_TEXT_WARM_GOLD } else { COLOR_TEXT_STARLIGHT },
            14.5,
            true,
            text_justify::LEFT,
        );
        let friendly_zone = if peer.zone.trim().is_empty() {
            "Main Menu".to_string()
        } else {
            format_map_display_name(&peer.zone)
        };
        let sub_str = format!(
            "{}   •   {}",
            if peer.ready { "Ready" } else { "Preparing" },
            friendly_zone
        );
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &sub_str,
            cx + 70.0,
            cy + 42.0,
            390.0,
            22.0,
            COLOR_TEXT_SUBTITLE,
            12.0,
            false,
            text_justify::LEFT,
        );

        let ping_str = if peer.is_local {
            "LOCAL".to_string()
        } else if let Some(ms) = peer.ping_ms {
            format!("{ms} ms")
        } else {
            "-- ms".to_string()
        };
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            &ping_str,
            cx + 474.0,
            cy + 25.0,
            96.0,
            24.0,
            color_mint(1.0),
            13.0,
            true,
            text_justify::RIGHT,
        );

        if model.is_host && !peer.is_local {
            if let Some(vis) = ue_ui::add_night_sky_button(
                g,
                world,
                pc,
                wt,
                inner,
                "kick",
                cx + 586.0,
                cy + 20.0,
                100.0,
                38.0,
                color_coral(0.88),
                COLOR_TEXT_CREAM,
                12.5,
            ) {
                registry.register(vis.btn, CoopWidgetRole::MainKickLobbyPeer(peer.peer_id));
            }
        }
    }

    // Bottom Start / Leave Bar (Y=750..816): Host-only Start button; Guests see waiting status.
    if model.is_host {
        let start_lbl = if model.roster.len() <= 1 {
            "start solo & allow drop-in"
        } else {
            "start co-op game"
        };
        if let Some(vis) = ue_ui::add_night_sky_button(
            g,
            world,
            pc,
            wt,
            inner,
            start_lbl,
            SAFE_LEFT,
            754.0,
            380.0,
            56.0,
            color_mint(0.95),
            COLOR_TEXT_ESPRESSO,
            16.0,
        ) {
            registry.register(vis.btn, CoopWidgetRole::MainStartGame);
        }
    } else {
        ue_ui::add_night_sky_card(
            g,
            wt,
            inner,
            SAFE_LEFT,
            754.0,
            660.0,
            56.0,
            COLOR_CARD_ELEVATED,
            true,
        );
        let guest_wait_txt = if model.save_iso_active {
            "Co-op world synced — waiting for host to start..."
        } else {
            "Waiting for host to start co-op game..."
        };
        let _ = ue_ui::add_label(
            g,
            wt,
            inner,
            guest_wait_txt,
            188.0,
            768.0,
            620.0,
            28.0,
            if model.save_iso_active {
                color_mint(1.0)
            } else {
                COLOR_TEXT_WARM_GOLD
            },
            14.5,
            true,
            text_justify::LEFT,
        );
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "leave lobby",
        1352.0,
        754.0,
        280.0,
        56.0,
        color_coral(0.90),
        COLOR_TEXT_CREAM,
        15.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainLeaveLobby);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn build_join_browse_view(
    g: &EngineGlobals,
    world: *mut UObject,
    pc: *mut UObject,
    wt: *mut UObject,
    inner: *mut UObject,
    registry: &mut CoopUiRegistry,
    model: &CoopRenderModel,
    join_input_box: &mut FWeakObjectPtr,
) {
    // Top Code / IP Join Bar (Y=184..280)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        184.0,
        SAFE_WIDTH,
        96.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        "CODE OR IP:PORT",
        186.0,
        217.0,
        200.0,
        30.0,
        COLOR_TEXT_WARM_GOLD,
        14.0,
        true,
        text_justify::LEFT,
    );

    // Styled dark midnight-glass rounded input container + high-contrast UEditableTextBox
    // (avoid rectangular top-rim card behind rounded pill so no divider protrudes past corners).
    if let Some(box_bg) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border") {
        ue_ui::set_border_material(g, box_bg, PATH_MAT_BORDER_TEXTBG);
        ue_ui::set_border_color(g, box_bg, COLOR_INPUT_BG);
        ue_ui::set_widget_visibility(g, box_bg, slate_visibility::HIT_TEST_INVISIBLE);
        let _ = ue_ui::add_child_to_canvas(g, inner, box_bg, 396.0, 206.0, 616.0, 50.0);
    }
    if let Some(etb) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.EditableTextBox") {
        ue_ui::style_editable_text_box(
            g,
            etb,
            COLOR_INPUT_BG,
            COLOR_TEXT_STARLIGHT,
            "enter 6-char code or ip:port",
        );
        let _ = ue_ui::add_child_to_canvas(g, inner, etb, 408.0, 212.0, 592.0, 38.0);
        let _ = ue_ui::set_editable_text_box_foreground_color(g, etb, COLOR_TEXT_STARLIGHT);
        if !model.join_input.is_empty() {
            let _ = ue_ui::set_editable_text_box_text(g, etb, &model.join_input);
        }
        let w = ue_ui::make_weak(g, etb);
        registry.register(w, CoopWidgetRole::MainJoinCodeInput);
        *join_input_box = w;
    }

    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "join",
        1030.0,
        206.0,
        260.0,
        50.0,
        color_mint(0.94),
        COLOR_TEXT_ESPRESSO,
        15.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainJoinSubmit);
    }
    if let Some(vis) = ue_ui::add_night_sky_button(
        g,
        world,
        pc,
        wt,
        inner,
        "refresh lobbies",
        1306.0,
        206.0,
        306.0,
        50.0,
        COLOR_SKY_BLUE,
        COLOR_TEXT_ESPRESSO,
        14.0,
    ) {
        registry.register(vis.btn, CoopWidgetRole::MainRefreshLobbies);
    }

    // Left Card: Public Steam Lobbies
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        SAFE_LEFT,
        298.0,
        720.0,
        522.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &format!("PUBLIC STEAM LOBBIES ({})", model.public_lobbies.len()),
        186.0,
        310.0,
        460.0,
        26.0,
        COLOR_TEXT_WARM_GOLD,
        14.5,
        true,
        text_justify::LEFT,
    );
    if model.public_lobbies.is_empty() {
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            "No public Steam lobbies found yet — click 'refresh lobbies' or enter a 6-char code above.",
            186.0,
            364.0,
            680.0,
            52.0,
            COLOR_TEXT_SUBTITLE,
            13.0,
            false,
            text_justify::LEFT,
        );
    } else {
        for (i, lob) in model.public_lobbies.iter().take(6).enumerate() {
            let ly = 350.0 + (i as f64) * 76.0;
            let bg = if i % 2 == 0 { COLOR_ROW_EVEN } else { COLOR_ROW_ODD };
            ue_ui::add_night_sky_card(g, wt, inner, 184.0, ly, 684.0, 66.0, bg, false);
            let title = format!("{}  [{}]", lob.host_name, lob.join_code);
            let sub = format!(
                "{}  •  {}/{} players  •  skip: {}",
                format_map_display_name(&lob.map_name),
                lob.members,
                lob.max_members,
                format_cutscene_skip_mode_str(&lob.skip_mode)
            );
            let _ = ue_ui::add_label(
                g, wt, inner, &title, 200.0, ly + 8.0, 490.0, 24.0, COLOR_TEXT_STARLIGHT, 13.5, true,
                text_justify::LEFT,
            );
            let _ = ue_ui::add_label(
                g, wt, inner, &sub, 200.0, ly + 36.0, 490.0, 20.0, COLOR_TEXT_SUBTITLE, 11.5, false,
                text_justify::LEFT,
            );
            if let Some(vis) = ue_ui::add_night_sky_button(
                g,
                world,
                pc,
                wt,
                inner,
                "join",
                720.0,
                ly + 14.0,
                132.0,
                38.0,
                color_mint(0.92),
                COLOR_TEXT_ESPRESSO,
                13.0,
            ) {
                registry.register(vis.btn, CoopWidgetRole::MainJoinLobbyId(lob.lobby_id));
            }
        }
    }

    // Right Card: LAN Games (UDP:27778)
    ue_ui::add_night_sky_card(
        g,
        wt,
        inner,
        912.0,
        298.0,
        720.0,
        522.0,
        COLOR_TWILIGHT_CARD,
        true,
    );
    let _ = ue_ui::add_label(
        g,
        wt,
        inner,
        &format!("LAN GAMES — UDP:27778 ({})", model.lan_hosts.len()),
        932.0,
        310.0,
        500.0,
        26.0,
        COLOR_TEXT_WARM_GOLD,
        14.5,
        true,
        text_justify::LEFT,
    );
    if model.lan_hosts.is_empty() {
        let _ = ue_ui::add_wrapped_label(
            g,
            wt,
            inner,
            "Listening for nearby LAN towns on UDP:27778 — or type ip:port above for Direct IP.",
            932.0,
            364.0,
            680.0,
            52.0,
            COLOR_TEXT_SUBTITLE,
            13.0,
            false,
            text_justify::LEFT,
        );
    } else {
        for (i, lan) in model.lan_hosts.iter().take(6).enumerate() {
            let ly = 350.0 + (i as f64) * 76.0;
            let bg = if i % 2 == 0 { COLOR_ROW_EVEN } else { COLOR_ROW_ODD };
            ue_ui::add_night_sky_card(g, wt, inner, 930.0, ly, 684.0, 66.0, bg, false);
            let title = format!("{}  ({})", lan.host_name, lan.addr);
            let sub = format!(
                "{}  •  {}/{} players{}",
                format_map_display_name(&lan.zone_name),
                lan.player_count,
                lan.max_players,
                if lan.in_progress { "  •  In Progress" } else { "" }
            );
            let _ = ue_ui::add_label(
                g, wt, inner, &title, 946.0, ly + 8.0, 490.0, 24.0, COLOR_TEXT_STARLIGHT, 13.5, true,
                text_justify::LEFT,
            );
            let _ = ue_ui::add_label(
                g, wt, inner, &sub, 946.0, ly + 36.0, 490.0, 20.0, COLOR_TEXT_SUBTITLE, 11.5, false,
                text_justify::LEFT,
            );
            if let Some(vis) = ue_ui::add_night_sky_button(
                g,
                world,
                pc,
                wt,
                inner,
                "join",
                1466.0,
                ly + 14.0,
                132.0,
                38.0,
                COLOR_SKY_BLUE,
                COLOR_TEXT_ESPRESSO,
                13.0,
            ) {
                registry.register(vis.btn, CoopWidgetRole::MainJoinLanAddr(lan.addr.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_menu_button_style_cache_skips_unchanged_refreshes_and_resets() {
        let base = COLOR_SKY_BLUE;
        let shadow = darken_linear(base, 0.56);
        let text = Some(COLOR_TEXT_ESPRESSO);
        let btn_a = 0x3000_1000usize;
        let btn_b = 0x3000_2000usize;

        let mut cache = ButtonStyleCache::recorded(btn_a, "multiplayer", base, shadow, text);
        // Repeated 0.35s sync ticks do not rewrite unchanged button label/colors.
        assert!(!cache.mark_if_dirty(btn_a, "multiplayer", base, shadow, text));
        assert!(!cache.mark_if_dirty(btn_a, "multiplayer", base, shadow, text));

        // Re-instantiated main menu button pointer or color change re-applies cleanly.
        assert!(cache.mark_if_dirty(btn_b, "multiplayer", base, shadow, text));
        assert!(!cache.mark_if_dirty(btn_b, "multiplayer", base, shadow, text));
        assert!(cache.mark_if_dirty(btn_b, "multiplayer", COLOR_LILAC, shadow, text));

        cache.reset();
        assert!(cache.mark_if_dirty(btn_b, "multiplayer", COLOR_LILAC, shadow, text));
    }

    #[test]
    fn main_menu_zigzag_x_preserves_alternating_cadence_with_and_without_continue() {
        // Fresh save (no Continue): New Game shifts LEFT to Options X, Multiplayer stays RIGHT at ref X.
        // Visible stack: New Game (L) -> Multiplayer (R) -> Options (L) -> Quit (R).
        let (new_x, mp_x, cont_x) = compute_main_menu_zigzag_x(1507.0, Some(1424.0), None);
        assert_eq!(new_x, 1424.0);
        assert_eq!(mp_x, 1507.0);
        assert_eq!(cont_x, None);
        assert!(new_x < mp_x && mp_x > 1424.0 && 1424.0 < 1540.0);

        // Story save (with Continue): Continue stays RIGHT -> New Game (L) -> Multiplayer (R) -> Options (L) -> Quit (R).
        let (new_x2, mp_x2, cont_x2) =
            compute_main_menu_zigzag_x(1507.0, Some(1424.0), Some(1512.0));
        assert_eq!(cont_x2, Some(1512.0));
        assert_eq!(new_x2, 1424.0);
        assert_eq!(mp_x2, 1507.0);
        assert!(cont_x2.unwrap() > new_x2 && new_x2 < mp_x2);

        // Missing Options fallback uses `-78.0` px left offset.
        let (fallback_new, fallback_mp, fallback_cont) =
            compute_main_menu_zigzag_x(1507.0, None, Some(1429.0));
        assert_eq!(fallback_new, 1429.0);
        assert_eq!(fallback_mp, 1507.0);
        // If Continue ever collided with left_x, clamp Continue cleanly to right_x (`ref_x`).
        assert_eq!(fallback_cont, Some(1507.0));
    }

    #[test]
    fn main_menu_vertical_layout_derives_spacing_dynamically_from_live_umg_gap() {
        // 4-button layout with same-space options gap of 96 px (btn_h = 80) keeps full 96 px step.
        let v4 = compute_main_menu_vertical_layout(600.0, 80.0, Some(696.0), None, Some((100.0, 320.0)));
        assert_eq!(v4.step_y, 96.0);
        assert_eq!(v4.multiplayer_y, 600.0);
        assert_eq!(v4.new_game_y, 504.0);
        assert_eq!(v4.continue_y, None);

        // 5-button layout tightens step_y to <= 1.08 * btn_h and lifts Logo clear of Continue.
        let v5 = compute_main_menu_vertical_layout(600.0, 80.0, Some(696.0), Some(504.0), Some((100.0, 320.0)));
        assert!((v5.step_y - 86.4).abs() < 1e-6);
        assert_eq!(v5.multiplayer_y, 600.0);
        assert!((v5.new_game_y - 513.6).abs() < 1e-6);
        let cont_y = v5.continue_y.expect("continue_y");
        assert!((cont_y - 417.6).abs() < 1e-6);
        let logo_y = v5.logo_y.expect("logo_y");
        assert!(logo_y >= 16.0 && logo_y + 320.0 <= cont_y - 16.0);

        // Missing Options falls back to 1.15 * btn_h when 4 buttons are visible.
        let fb = compute_main_menu_vertical_layout(600.0, 80.0, None, None, Some((80.0, 260.0)));
        assert!((fb.step_y - 92.0).abs() < 1e-6);
        assert_eq!(fb.new_game_y, 508.0);
        assert_eq!(fb.multiplayer_y, 600.0);
        // Negative anchor-relative Logo Y shifts up by 30% on 4-button menus and never clamps positive.
        let neg = compute_main_menu_vertical_layout(600.0, 80.0, Some(696.0), None, Some((-240.0, 320.0)));
        assert!((neg.logo_y.unwrap() - (-240.0 - 96.0 * 0.30)).abs() < 1e-6);
    }

    #[test]
    fn main_menu_five_button_1080p_logo_clearance() {
        // Exact W_MainMenu_C CanvasPanelSlot geometry measured at 1920x1080 (alignment = [0, 0]).
        const SCREEN_H: f64 = 1080.0;
        const LOGO_ANCHOR_Y: f64 = 0.2543;
        const LOGO_PRE_POS_Y: f64 = -234.66;
        const LOGO_SIZE_Y: f64 = 469.79;
        // Visible "Light Up The Town" lettering sits inside [60.3, 404.3] px of the 469.79 px box.
        const LOGO_TOP_PAD: f64 = 60.3;
        const LOGO_INK_BOTTOM_OFF: f64 = 404.3;

        const CONT_ANCHOR_Y: f64 = 0.5542;
        const CONT_PRE_POS_Y: f64 = -51.10;
        const NEW_ANCHOR_Y: f64 = 0.6556;
        const NEW_PRE_POS_Y: f64 = -48.71;
        const OPT_ANCHOR_Y: f64 = 0.7625;
        const OPT_POS_Y: f64 = -48.32;
        const BTN_H: f64 = 97.93;

        // 5-button layout (button_continue visible): tightened row step and 50% Logo lift.
        let v5 = compute_main_menu_vertical_layout(
            NEW_PRE_POS_Y,
            BTN_H,
            Some(OPT_POS_Y),
            Some(CONT_PRE_POS_Y),
            Some((LOGO_PRE_POS_Y, LOGO_SIZE_Y)),
        );
        let expected_step5 = BTN_H * 1.08;
        assert!((v5.step_y - expected_step5).abs() < 1e-6);

        let logo_box_top = LOGO_ANCHOR_Y * SCREEN_H + v5.logo_y.expect("logo_y");
        let logo_ink_top = logo_box_top + LOGO_TOP_PAD;
        let logo_ink_bottom = logo_box_top + LOGO_INK_BOTTOM_OFF;
        let cont_top = CONT_ANCHOR_Y * SCREEN_H + v5.continue_y.expect("continue_y");
        let new_top = NEW_ANCHOR_Y * SCREEN_H + v5.new_game_y;
        let mp_top = NEW_ANCHOR_Y * SCREEN_H + v5.multiplayer_y;
        let opt_top = OPT_ANCHOR_Y * SCREEN_H + OPT_POS_Y;

        assert!(logo_ink_top >= 30.0, "expected >=30 px top headroom above Logo, got {logo_ink_top}");
        assert!(
            cont_top - logo_ink_bottom >= 40.0,
            "expected >=40 px open air between Logo and Continue, got {}",
            cont_top - logo_ink_bottom
        );
        assert!(cont_top + BTN_H < new_top, "Continue must not overlap New Game");
        assert!(new_top + BTN_H < mp_top, "New Game must not overlap Multiplayer");
        assert!(mp_top + BTN_H < opt_top, "Multiplayer must not overlap Settings");

        // 4-button layout (button_continue hidden) keeps exact 1.15*h step and 30% Logo lift.
        let v4 = compute_main_menu_vertical_layout(
            NEW_PRE_POS_Y,
            BTN_H,
            Some(OPT_POS_Y),
            None,
            Some((LOGO_PRE_POS_Y, LOGO_SIZE_Y)),
        );
        let expected_step4 = BTN_H * 1.15;
        assert!((v4.step_y - expected_step4).abs() < 1e-6);
        assert!((v4.logo_y.unwrap() - (LOGO_PRE_POS_Y - expected_step4 * 0.30)).abs() < 1e-6);
    }

    #[test]
    fn main_menu_effective_opacity_takes_min_finite_clamped() {
        assert_eq!(effective_main_menu_opacity(&[]), None);
        assert_eq!(
            effective_main_menu_opacity(&[None, Some(f32::NAN), Some(f32::INFINITY)]),
            None
        );
        assert_eq!(
            effective_main_menu_opacity(&[Some(1.0), Some(0.6), Some(0.8), Some(1.0)]),
            Some(0.6)
        );
        assert_eq!(
            effective_main_menu_opacity(&[Some(f32::NAN), Some(-0.25), Some(0.4)]),
            Some(0.0)
        );
        assert_eq!(
            effective_main_menu_opacity(&[Some(1.5), Some(2.0)]),
            Some(1.0)
        );
    }

    #[test]
    fn main_menu_fade_curve_and_can_wake_hit_test_lock() {
        let curve = [
            (1.0_f32, slate_visibility::VISIBLE),
            (0.6, slate_visibility::HIT_TEST_INVISIBLE),
            (0.2, slate_visibility::HIT_TEST_INVISIBLE),
            (0.0, slate_visibility::COLLAPSED),
        ];
        for (op, expected_vis) in curve {
            assert_eq!(
                effective_main_menu_visibility(Some(slate_visibility::VISIBLE), op, true),
                expected_vis,
                "opacity={op}"
            );
        }

        // CanWake == false locks hit-testing even at full opacity, and still collapses at <= 0.01.
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::VISIBLE), 1.0, false),
            slate_visibility::HIT_TEST_INVISIBLE
        );
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::VISIBLE), 0.95, true),
            slate_visibility::VISIBLE
        );
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::VISIBLE), 0.949, true),
            slate_visibility::HIT_TEST_INVISIBLE
        );
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::VISIBLE), 0.011, true),
            slate_visibility::HIT_TEST_INVISIBLE
        );
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::VISIBLE), 0.01, true),
            slate_visibility::COLLAPSED
        );
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::VISIBLE), 0.01, false),
            slate_visibility::COLLAPSED
        );
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::VISIBLE), f32::NAN, true),
            slate_visibility::COLLAPSED
        );

        // Mirrors hidden/collapsed ref_btn visibility even at full opacity.
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::HIDDEN), 1.0, true),
            slate_visibility::HIDDEN
        );
        assert_eq!(
            effective_main_menu_visibility(Some(slate_visibility::COLLAPSED), 1.0, true),
            slate_visibility::COLLAPSED
        );
    }

    #[test]
    fn host_setup_lan_port_row_is_garland_safe_and_above_create_lobby() {
        let (x, y, w, h) = (970.0, 626.0, 638.0, 82.0);
        assert!(is_within_garland_safe_bounds(x, y, w, h));
        assert!(y + h < 724.0, "LAN port row must stay strictly above create lobby button");
        assert!(y > 530.0 + 82.0, "LAN port row must sit cleanly below transport mode row");
    }
}
