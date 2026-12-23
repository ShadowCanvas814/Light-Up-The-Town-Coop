//! Starlight Flight controller, swoop banking math, aura light sync, and Wwise cues.
//!
//! Keeps all flight physics, input edge detection, hover bobbing, and aura blending in pure Rust
//! (`StarlightFlightController`) so every transition is unit-testable outside Unreal Engine.

use core::mem::size_of;

use lutt_protocol::clamp_move_speed_pct;
use lutt_protocol::messages::{pose_flags, FlightMode};
use lutt_ue5::{
    fname_from_str, global_name_pool, is_readable_range, resolve_property_offset,
    static_find_object, static_load_object, with_mod_call_guard, EFindName, EngineGlobals, FKey,
    FLinearColor, FName, FQuat, FRotator, FTransform, FVector, FWeakObjectPtr, UFunction, UObject,
};

use crate::sync::sanitize_dt;
use crate::ui::registry::ue_ui;

pub const MOVE_FALLING: u8 = 3;
pub const MOVE_FLYING: u8 = 5;

pub const DOUBLE_TAP_WINDOW_SECS: f32 = 0.32;
pub const AUTO_LAND_HOLD_SECS: f32 = 0.25;
pub const BASE_FLIGHT_SPEED_CM_S: f32 = 550.0;
pub const FLIGHT_BOOST_MULTIPLIER: f32 = 2.1;
pub const BASE_ASCEND_SPEED_CM_S: f32 = 380.0;
pub const BASE_DESCEND_SPEED_CM_S: f32 = 380.0;
pub const BOOST_ASCEND_MULTIPLIER: f32 = 1.35;

pub const GLIDE_FORWARD_THRESHOLD: f32 = 0.2;
pub const GLIDE_DEADZONE_DEG: f32 = 15.0;
pub const GLIDE_NORMAL_FACTOR: f32 = 0.55;
pub const GLIDE_BOOST_FACTOR: f32 = 1.0;

pub const NORMAL_MAX_ROLL_BANK_DEG: f32 = 14.0;
pub const NORMAL_PITCH_TILT_DEG: f32 = 6.0;
pub const BOOST_MAX_ROLL_BANK_DEG: f32 = 14.0;
pub const BOOST_PITCH_TILT_DEG: f32 = 16.0;

pub const PATH_FLIGHT_JUMP_LOOP_ANIM: &str =
    "/Game/Blueprints/Player/Animation/Movement/JumpingFalling/Player_JumpLoop_01.Player_JumpLoop_01";
pub const FLIGHT_ANIM_SLOT_NAME: &str = "DefaultSlot";
pub const FLIGHT_ANIM_BLEND_IN_SECS: f32 = 0.18;
pub const FLIGHT_ANIM_BLEND_OUT_SECS: f32 = 0.22;
pub const FLIGHT_ANIM_PLAY_RATE: f32 = 0.72;
pub const FLIGHT_ANIM_LOOP_COUNT: i32 = 999;

pub const HOVER_BOB_AMP_CM: f32 = 3.5;
pub const HOVER_BOB_FREQ_RAD_S: f32 = 2.2;
pub const HOVER_BOB_FADE_SPEED_CM_S: f32 = 180.0;

pub const FLIGHT_VEL_SMOOTH_RATE: f32 = 7.0;
pub const FLIGHT_TILT_SMOOTH_RATE: f32 = 8.0;
pub const FLIGHT_AURA_BLEND_RATE: f32 = 8.0;

pub const FLIGHT_AURA_NORMAL_COLOR: [f32; 3] = [1.0, 0.82, 0.38];
pub const FLIGHT_AURA_NORMAL_RADIUS: f32 = 240.0;
pub const FLIGHT_AURA_NORMAL_INTENSITY: f32 = 2.2;

pub const FLIGHT_AURA_BOOST_COLOR: [f32; 3] = [0.32, 0.96, 0.84];
pub const FLIGHT_AURA_BOOST_RADIUS: f32 = 320.0;
pub const FLIGHT_AURA_BOOST_INTENSITY: f32 = 3.8;

pub const LOCAL_SPARKLE_POOL_SIZE: usize = 14;
pub const REMOTE_SPARKLE_POOL_SIZE: usize = 8;

pub const PATH_SPARKLE_STATIC_MESH_ACTOR_CLASS: &str = "/Script/Engine.StaticMeshActor";
pub const PATH_SPARKLE_PLANE_MESH: &str = "/Engine/BasicShapes/Plane.Plane";
pub const PATH_SPARKLE_MATERIAL: &str =
    "/Game/Vefects/Free_Fire/Shared/Materials/MI_VFX_FireQuad_01.MI_VFX_FireQuad_01";
pub const PATH_SPARKLE_MASK_TEX: &str =
    "/Game/Hack_And_Slash_FX/Textures/Flare/T_VFX_Flare_15.T_VFX_Flare_15";
const PATH_KISMET_MATH_LIBRARY_CDO: &str = "/Script/Engine.Default__KismetMathLibrary";

pub const SPARKLE_DISSOLVE: f32 = -1.0;
pub const SPARKLE_DISTOR_INTENSITY: f32 = 0.20;
pub const SPARKLE_DEPTH_FADE: f32 = 0.0;
pub const SPARKLE_MASK_MULTI: f32 = 1.0;
pub const SPARKLE_NOISES_OPACITY_BOOST: f32 = 0.0;

pub const SPARKLE_HOVER_CADENCE_SECS: f32 = 0.18;
pub const SPARKLE_GLIDE_CADENCE_SECS: f32 = 0.065;
pub const SPARKLE_BOOST_CADENCE_SECS: f32 = 0.038;
pub const SPARKLE_MIN_SCALE: f32 = 0.24;
pub const SPARKLE_MAX_SCALE: f32 = 0.38;
pub const SPARKLE_SCATTER_CM: f32 = 26.0;
pub const SPARKLE_GLIDE_SPEED_THRESHOLD_CM_S: f32 = 25.0;
pub const SPARKLE_MIN_PEAK_EMISSIVE: f32 = 2.6;
pub const SPARKLE_MAX_PEAK_EMISSIVE: f32 = 5.0;

pub const PATH_FLIGHT_POINT_LIGHT_CLASS: &str = "/Script/Engine.PointLight";
const PATH_BP_LIB_CPP_CDO: &str = "/Script/LightUpTheTown.Default__BlueprintFunctionLibrary_CPP";

pub const SFX_FLIGHT_TAKEOFF: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_WhooshLight01.Play_UI_WhooshLight01";
pub const SFX_FLIGHT_LAND: &str =
    "/Game/WwiseAudio/Events/Default_Work_Unit/Play_UI_WhooshLight02.Play_UI_WhooshLight02";

#[inline]
fn sanitize_finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn exp_alpha(rate: f32, dt: f32) -> f32 {
    if dt <= 0.0 {
        0.0
    } else {
        1.0 - (-rate * dt).exp()
    }
}

/// Desired PointLight aura appearance during flight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlightAuraSpec {
    pub color: [f32; 3],
    pub radius: f32,
    pub intensity: f32,
}

/// Blends between warm gold hover aura (`0.0`) and aurora cyan swoop boost aura (`1.0`).
pub fn lerp_flight_aura_spec(boost_blend: f32) -> FlightAuraSpec {
    let t = sanitize_finite(boost_blend).clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| a + (b - a) * t;
    FlightAuraSpec {
        color: [
            lerp(FLIGHT_AURA_NORMAL_COLOR[0], FLIGHT_AURA_BOOST_COLOR[0]),
            lerp(FLIGHT_AURA_NORMAL_COLOR[1], FLIGHT_AURA_BOOST_COLOR[1]),
            lerp(FLIGHT_AURA_NORMAL_COLOR[2], FLIGHT_AURA_BOOST_COLOR[2]),
        ],
        radius: lerp(FLIGHT_AURA_NORMAL_RADIUS, FLIGHT_AURA_BOOST_RADIUS),
        intensity: lerp(FLIGHT_AURA_NORMAL_INTENSITY, FLIGHT_AURA_BOOST_INTENSITY),
    }
}

/// Computes visual `(pitch_deg, roll_deg)` lean for a flying local pawn or remote proxy.
pub fn compute_flight_bank_deg(vel_cm_s: [f32; 3], yaw_deg: f32, boosting: bool) -> (f32, f32) {
    let vx = sanitize_finite(vel_cm_s[0]);
    let vy = sanitize_finite(vel_cm_s[1]);
    let yaw_rad = sanitize_finite(yaw_deg).to_radians();
    let (sy, cy) = yaw_rad.sin_cos();

    let fwd_speed = vx * cy + vy * sy;
    let right_speed = vx * (-sy) + vy * cy;
    let ref_speed = if boosting {
        BASE_FLIGHT_SPEED_CM_S * FLIGHT_BOOST_MULTIPLIER
    } else {
        BASE_FLIGHT_SPEED_CM_S
    };
    let (max_pitch, max_roll) = if boosting {
        (BOOST_PITCH_TILT_DEG, BOOST_MAX_ROLL_BANK_DEG)
    } else {
        (NORMAL_PITCH_TILT_DEG, NORMAL_MAX_ROLL_BANK_DEG)
    };
    let pitch = (fwd_speed / ref_speed).clamp(-1.0, 1.0) * max_pitch;
    let roll = (right_speed / ref_speed).clamp(-1.0, 1.0) * max_roll;
    (pitch, roll)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FlightInput {
    pub move_forward: f32,
    pub move_right: f32,
    pub camera_pitch_deg: f32,
    pub camera_yaw_deg: f32,
    pub jump_kbm: bool,
    pub jump_pad: bool,
    pub toggle_f: bool,
    pub l3_down: bool,
    pub r3_down: bool,
    pub descend_kbm: bool,
    pub boost_kbm: bool,
    pub aiming: bool,
    pub on_ground: bool,
    pub paused: bool,
    pub in_bike: bool,
    pub host_flight_enabled: bool,
    pub move_speed_pct: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlightDisengageReason {
    UserToggle,
    AutoLand,
    HostDisabled,
    EnteredBike,
    ZoneChanged,
    LeftSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlightStepAction {
    None,
    Engaged,
    Disengaged { reason: FlightDisengageReason },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlightStepOutput {
    pub action: FlightStepAction,
    pub flying: bool,
    pub boosting: bool,
    pub desired_velocity_cm_s: [f32; 3],
    pub target_movement_mode: Option<u8>,
    pub mesh_bob_z_cm: f32,
    pub mesh_pitch_deg: f32,
    pub mesh_roll_deg: f32,
    pub boost_blend: f32,
    pub pose_bits: u8,
    pub reset_mesh: bool,
    pub destroy_aura_light: bool,
}

impl Default for FlightStepOutput {
    fn default() -> Self {
        Self {
            action: FlightStepAction::None,
            flying: false,
            boosting: false,
            desired_velocity_cm_s: [0.0; 3],
            target_movement_mode: None,
            mesh_bob_z_cm: 0.0,
            mesh_pitch_deg: 0.0,
            mesh_roll_deg: 0.0,
            boost_blend: 0.0,
            pose_bits: 0,
            reset_mesh: false,
            destroy_aura_light: false,
        }
    }
}

/// Pure-Rust state machine governing local Starlight Flight input, motion, hover bob, and aura.
#[derive(Debug, Clone, Default)]
pub struct StarlightFlightController {
    active: bool,
    boosting: bool,
    velocity: [f32; 3],
    bob_phase: f32,
    mesh_pitch_deg: f32,
    mesh_roll_deg: f32,
    boost_blend: f32,
    auto_land_timer: f32,
    kbm_jump_tap_age: Option<f32>,
    pad_jump_tap_age: Option<f32>,
    prev_jump_kbm: bool,
    prev_jump_pad: bool,
    prev_toggle_f: bool,
    prev_chord: bool,
}

impl StarlightFlightController {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_flying(&self) -> bool {
        self.active
    }

    #[inline]
    pub fn is_boosting(&self) -> bool {
        self.active && self.boosting
    }

    #[inline]
    pub fn pose_bits(&self) -> u8 {
        if !self.active {
            0
        } else if self.boosting {
            pose_flags::IS_FLYING | pose_flags::IS_FLIGHT_BOOST
        } else {
            pose_flags::IS_FLYING
        }
    }

    #[inline]
    pub fn boost_blend(&self) -> f32 {
        self.boost_blend
    }

    #[inline]
    pub fn velocity(&self) -> [f32; 3] {
        self.velocity
    }

    /// Forces immediate disengage (e.g. zone transition) while preserving edge tracking.
    pub fn on_zone_change(&mut self) -> FlightStepOutput {
        self.force_disengage(FlightDisengageReason::ZoneChanged)
    }

    /// Forces immediate disengage and clears tap timers on session leave.
    pub fn on_leave_session(&mut self) -> FlightStepOutput {
        self.kbm_jump_tap_age = None;
        self.pad_jump_tap_age = None;
        self.force_disengage(FlightDisengageReason::LeftSession)
    }

    fn force_disengage(&mut self, reason: FlightDisengageReason) -> FlightStepOutput {
        let was_active = self.active;
        self.active = false;
        self.boosting = false;
        self.velocity = [0.0; 3];
        self.bob_phase = 0.0;
        self.mesh_pitch_deg = 0.0;
        self.mesh_roll_deg = 0.0;
        self.boost_blend = 0.0;
        self.auto_land_timer = 0.0;
        if was_active {
            FlightStepOutput {
                action: FlightStepAction::Disengaged { reason },
                target_movement_mode: Some(MOVE_FALLING),
                reset_mesh: true,
                destroy_aura_light: true,
                ..FlightStepOutput::default()
            }
        } else {
            FlightStepOutput::default()
        }
    }

    fn update_tap_timer(timer: &mut Option<f32>, dt: f32, rising: bool) -> bool {
        if let Some(age) = timer.as_mut() {
            *age += dt;
            if *age > DOUBLE_TAP_WINDOW_SECS {
                *timer = None;
            }
        }
        if rising {
            if timer.is_some() {
                *timer = None;
                return true;
            }
            *timer = Some(0.0);
        }
        false
    }

    pub fn step(&mut self, input: FlightInput, raw_dt: f32) -> FlightStepOutput {
        let dt = sanitize_dt(raw_dt, 0.25);

        let kbm_jump_rise = input.jump_kbm && !self.prev_jump_kbm;
        let pad_jump_rise = input.jump_pad && !self.prev_jump_pad;
        let f_rise = input.toggle_f && !self.prev_toggle_f;
        let chord_down = input.l3_down && input.r3_down;
        let chord_rise = chord_down && !self.prev_chord;

        self.prev_jump_kbm = input.jump_kbm;
        self.prev_jump_pad = input.jump_pad;
        self.prev_toggle_f = input.toggle_f;
        self.prev_chord = chord_down;

        if !input.host_flight_enabled {
            self.kbm_jump_tap_age = None;
            self.pad_jump_tap_age = None;
            return self.force_disengage(FlightDisengageReason::HostDisabled);
        }
        if input.in_bike {
            self.kbm_jump_tap_age = None;
            self.pad_jump_tap_age = None;
            return self.force_disengage(FlightDisengageReason::EnteredBike);
        }

        if input.paused {
            self.kbm_jump_tap_age = None;
            self.pad_jump_tap_age = None;
            if self.active {
                self.velocity = [0.0; 3];
                self.auto_land_timer = 0.0;
                return FlightStepOutput {
                    action: FlightStepAction::None,
                    flying: true,
                    boosting: self.boosting,
                    desired_velocity_cm_s: [0.0; 3],
                    target_movement_mode: Some(MOVE_FLYING),
                    mesh_bob_z_cm: self.current_bob_z(),
                    mesh_pitch_deg: self.mesh_pitch_deg,
                    mesh_roll_deg: self.mesh_roll_deg,
                    boost_blend: self.boost_blend,
                    pose_bits: self.pose_bits(),
                    reset_mesh: false,
                    destroy_aura_light: false,
                };
            }
            return FlightStepOutput::default();
        }

        let kbm_dbl = Self::update_tap_timer(&mut self.kbm_jump_tap_age, dt, kbm_jump_rise);
        let pad_dbl = Self::update_tap_timer(&mut self.pad_jump_tap_age, dt, pad_jump_rise);
        let toggled = kbm_dbl || pad_dbl || f_rise || chord_rise;

        if !self.active {
            if toggled {
                self.active = true;
                self.boosting = false;
                self.velocity = [0.0; 3];
                self.bob_phase = 0.0;
                self.mesh_pitch_deg = 0.0;
                self.mesh_roll_deg = 0.0;
                self.boost_blend = 0.0;
                self.auto_land_timer = 0.0;
                return FlightStepOutput {
                    action: FlightStepAction::Engaged,
                    flying: true,
                    target_movement_mode: Some(MOVE_FLYING),
                    pose_bits: pose_flags::IS_FLYING,
                    ..FlightStepOutput::default()
                };
            }
            return FlightStepOutput::default();
        }

        if toggled {
            return self.force_disengage(FlightDisengageReason::UserToggle);
        }

        let mut fwd = sanitize_finite(input.move_forward).clamp(-1.0, 1.0);
        let mut right = sanitize_finite(input.move_right).clamp(-1.0, 1.0);
        let horiz_len = (fwd * fwd + right * right).sqrt();
        if horiz_len > 1.0 {
            fwd /= horiz_len;
            right /= horiz_len;
        }
        let moving_stick = horiz_len > 0.15;

        let ascend = input.jump_kbm || input.jump_pad;
        let descend = input.descend_kbm || (input.l3_down && !chord_down && !moving_stick);
        let boosting = input.boost_kbm || (input.l3_down && !chord_down && moving_stick);
        self.boosting = boosting;

        if descend && input.on_ground {
            self.auto_land_timer += dt;
            if self.auto_land_timer >= AUTO_LAND_HOLD_SECS {
                return self.force_disengage(FlightDisengageReason::AutoLand);
            }
        } else {
            self.auto_land_timer = 0.0;
        }

        let speed_mul = clamp_move_speed_pct(input.move_speed_pct) as f32 / 100.0;
        let boost_mul = if boosting {
            FLIGHT_BOOST_MULTIPLIER
        } else {
            1.0
        };
        let horiz_speed = BASE_FLIGHT_SPEED_CM_S * speed_mul * boost_mul;

        let yaw_rad = sanitize_finite(input.camera_yaw_deg).to_radians();
        let (sy, cy) = yaw_rad.sin_cos();
        let target_vx = (cy * fwd - sy * right) * horiz_speed;
        let target_vy = (sy * fwd + cy * right) * horiz_speed;

        let target_vz = if ascend && !descend {
            let b = if boosting { BOOST_ASCEND_MULTIPLIER } else { 1.0 };
            BASE_ASCEND_SPEED_CM_S * speed_mul * b
        } else if descend && !ascend {
            -BASE_DESCEND_SPEED_CM_S * speed_mul
        } else if fwd > GLIDE_FORWARD_THRESHOLD && !input.aiming {
            let pitch = sanitize_finite(input.camera_pitch_deg).clamp(-89.0, 89.0);
            if pitch.abs() <= GLIDE_DEADZONE_DEG {
                0.0
            } else {
                let eff_deg = pitch.signum() * (pitch.abs() - GLIDE_DEADZONE_DEG);
                let factor = if boosting {
                    GLIDE_BOOST_FACTOR
                } else {
                    GLIDE_NORMAL_FACTOR
                };
                horiz_speed * eff_deg.to_radians().sin() * factor
            }
        } else {
            0.0
        };

        let vel_alpha = exp_alpha(FLIGHT_VEL_SMOOTH_RATE, dt);
        self.velocity[0] += (target_vx - self.velocity[0]) * vel_alpha;
        self.velocity[1] += (target_vy - self.velocity[1]) * vel_alpha;
        self.velocity[2] += (target_vz - self.velocity[2]) * vel_alpha;

        self.bob_phase = (self.bob_phase + dt * HOVER_BOB_FREQ_RAD_S) % core::f32::consts::TAU;
        let (tgt_pitch, tgt_roll) =
            compute_flight_bank_deg(self.velocity, input.camera_yaw_deg, boosting);
        let tilt_alpha = exp_alpha(FLIGHT_TILT_SMOOTH_RATE, dt);
        self.mesh_pitch_deg += (tgt_pitch - self.mesh_pitch_deg) * tilt_alpha;
        self.mesh_roll_deg += (tgt_roll - self.mesh_roll_deg) * tilt_alpha;

        let blend_target = if boosting { 1.0 } else { 0.0 };
        let blend_alpha = exp_alpha(FLIGHT_AURA_BLEND_RATE, dt);
        self.boost_blend += (blend_target - self.boost_blend) * blend_alpha;

        FlightStepOutput {
            action: FlightStepAction::None,
            flying: true,
            boosting,
            desired_velocity_cm_s: self.velocity,
            target_movement_mode: Some(MOVE_FLYING),
            mesh_bob_z_cm: self.current_bob_z(),
            mesh_pitch_deg: self.mesh_pitch_deg,
            mesh_roll_deg: self.mesh_roll_deg,
            boost_blend: self.boost_blend,
            pose_bits: self.pose_bits(),
            reset_mesh: false,
            destroy_aura_light: false,
        }
    }

    fn current_bob_z(&self) -> f32 {
        let speed_mag = (self.velocity[0] * self.velocity[0]
            + self.velocity[1] * self.velocity[1]
            + self.velocity[2] * self.velocity[2])
            .sqrt();
        let idle_weight = (1.0 - speed_mag / HOVER_BOB_FADE_SPEED_CM_S).clamp(0.0, 1.0);
        self.bob_phase.sin() * HOVER_BOB_AMP_CM * idle_weight
    }
}

/// Saved `CharacterMesh0` baseline relative transform restored when flight disengages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlightMeshBaseline {
    pub loc: [f64; 3],
    pub rot_pyr_deg: [f64; 3],
}

/// Plays the verified Wwise takeoff cue (`Play_UI_WhooshLight01`).
pub unsafe fn play_flight_takeoff_cue(g: &EngineGlobals, world: *mut UObject) {
    if !world.is_null() {
        ue_ui::play_wwise_sfx(g, world, SFX_FLIGHT_TAKEOFF);
    }
}

/// Plays the verified Wwise landing/disengage cue (`Play_UI_WhooshLight02`).
pub unsafe fn play_flight_land_cue(g: &EngineGlobals, world: *mut UObject) {
    if !world.is_null() {
        ue_ui::play_wwise_sfx(g, world, SFX_FLIGHT_LAND);
    }
}

/// Samples live KB+M and gamepad inputs for `StarlightFlightController::step`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sample_flight_input(
    g: &EngineGlobals,
    pc: *mut UObject,
    pawn: *mut UObject,
    host_flight_enabled: bool,
    move_speed_pct: u16,
    paused: bool,
    in_bike: bool,
    aiming: bool,
) -> FlightInput {
    let mut input = FlightInput {
        host_flight_enabled,
        move_speed_pct,
        paused,
        in_bike,
        aiming,
        ..FlightInput::default()
    };
    if pc.is_null() || !is_readable_range(pc as usize, size_of::<UObject>()) {
        return input;
    }

    input.jump_kbm = ue_ui::is_input_key_down(g, pc, "SpaceBar");
    input.jump_pad = ue_ui::is_input_key_down(g, pc, "Gamepad_FaceButton_Bottom");
    input.toggle_f = ue_ui::is_input_key_down(g, pc, "F");
    input.l3_down = ue_ui::is_input_key_down(g, pc, "Gamepad_LeftThumbstick");
    input.r3_down = ue_ui::is_input_key_down(g, pc, "Gamepad_RightThumbstick");
    input.descend_kbm = ue_ui::is_input_key_down(g, pc, "LeftControl")
        || ue_ui::is_input_key_down(g, pc, "C");
    input.boost_kbm = ue_ui::is_input_key_down(g, pc, "LeftShift");

    let mut fwd = 0.0f32;
    if ue_ui::is_input_key_down(g, pc, "W") || ue_ui::is_input_key_down(g, pc, "Up") {
        fwd += 1.0;
    }
    if ue_ui::is_input_key_down(g, pc, "S") || ue_ui::is_input_key_down(g, pc, "Down") {
        fwd -= 1.0;
    }
    let mut right = 0.0f32;
    if ue_ui::is_input_key_down(g, pc, "D") || ue_ui::is_input_key_down(g, pc, "Right") {
        right += 1.0;
    }
    if ue_ui::is_input_key_down(g, pc, "A") || ue_ui::is_input_key_down(g, pc, "Left") {
        right -= 1.0;
    }
    let pad_y = read_analog_key_state(g, pc, "Gamepad_LeftY");
    let pad_x = read_analog_key_state(g, pc, "Gamepad_LeftX");
    if pad_y.abs() > fwd.abs() {
        fwd = pad_y;
    }
    if pad_x.abs() > right.abs() {
        right = pad_x;
    }
    input.move_forward = fwd.clamp(-1.0, 1.0);
    input.move_right = right.clamp(-1.0, 1.0);

    if let Some(rot) = read_control_rotation(g, pc) {
        input.camera_pitch_deg = normalize_pitch_deg(rot.pitch as f32);
        input.camera_yaw_deg = rot.yaw as f32;
    }
    if !pawn.is_null() && is_readable_range(pawn as usize, size_of::<UObject>()) {
        input.on_ground = read_is_moving_on_ground(g, pawn);
    }
    input
}

/// Decides whether the dynamic floating flight animation should be started this tick.
#[inline]
pub const fn should_start_flight_anim(
    flying: bool,
    has_active_montage: bool,
    active_matches_tracked: bool,
    any_montage_playing: bool,
) -> bool {
    flying && !has_active_montage && !active_matches_tracked && !any_montage_playing
}

/// Decides whether the tracked dynamic flight montage should be stopped this tick.
#[inline]
pub const fn should_stop_flight_anim(flying: bool, has_tracked_montage: bool) -> bool {
    !flying && has_tracked_montage
}

/// Applies one `FlightStepOutput` to the local pawn, its `CharacterMesh0`, flight pose, and aura light.
pub unsafe fn apply_local_flight_step(
    g: &EngineGlobals,
    pawn: *mut UObject,
    step: &FlightStepOutput,
    mesh_baseline: &mut Option<FlightMeshBaseline>,
    aura_light_weak: &mut FWeakObjectPtr,
    flight_montage_weak: &mut FWeakObjectPtr,
) {
    if pawn.is_null() || !is_readable_range(pawn as usize, size_of::<UObject>()) {
        if step.destroy_aura_light {
            destroy_flight_aura_light(g, aura_light_weak);
        }
        if step.reset_mesh {
            *mesh_baseline = None;
        }
        if !step.flying {
            *flight_montage_weak = FWeakObjectPtr::INVALID;
        }
        return;
    }

    let char_mesh = ue_ui::read_obj_prop(g, pawn, "CharacterMesh0")
        .or_else(|| ue_ui::read_obj_prop(g, pawn, "Mesh"));

    if matches!(step.action, FlightStepAction::Engaged) {
        if let Some(mesh) = char_mesh {
            *mesh_baseline = Some(FlightMeshBaseline {
                loc: read_comp_relative_loc(g, mesh).unwrap_or([0.0; 3]),
                rot_pyr_deg: read_comp_relative_rot(g, mesh).unwrap_or([0.0, -90.0, 0.0]),
            });
        }
        if let Some(world) = ue_ui::get_live_gworld(g) {
            play_flight_takeoff_cue(g, world);
        }
    }

    if let Some(mode) = step.target_movement_mode {
        set_character_movement_mode(g, pawn, mode);
    }

    if step.flying {
        write_character_velocity(g, pawn, step.desired_velocity_cm_s);
        if let Some(mesh) = char_mesh {
            let base = mesh_baseline.get_or_insert_with(|| FlightMeshBaseline {
                loc: read_comp_relative_loc(g, mesh).unwrap_or([0.0; 3]),
                rot_pyr_deg: read_comp_relative_rot(g, mesh).unwrap_or([0.0, -90.0, 0.0]),
            });
            set_comp_relative_loc(
                g,
                mesh,
                [base.loc[0], base.loc[1], base.loc[2] + step.mesh_bob_z_cm as f64],
            );
            set_comp_relative_rot(
                g,
                mesh,
                [
                    base.rot_pyr_deg[0] + step.mesh_pitch_deg as f64,
                    base.rot_pyr_deg[1],
                    base.rot_pyr_deg[2] + step.mesh_roll_deg as f64,
                ],
            );
        }
        sync_flight_aura_light(g, pawn, aura_light_weak, true, step.boost_blend, false);
    }

    sync_local_flight_anim(g, char_mesh, step.flying, flight_montage_weak);

    if step.reset_mesh {
        if let (Some(mesh), Some(base)) = (char_mesh, *mesh_baseline) {
            set_comp_relative_loc(g, mesh, base.loc);
            set_comp_relative_rot(g, mesh, base.rot_pyr_deg);
        }
        *mesh_baseline = None;
    }

    if step.destroy_aura_light {
        destroy_flight_aura_light(g, aura_light_weak);
    }

    if matches!(step.action, FlightStepAction::Disengaged { .. }) {
        if let Some(world) = ue_ui::get_live_gworld(g) {
            play_flight_land_cue(g, world);
        }
    }
}

unsafe fn sync_local_flight_anim(
    g: &EngineGlobals,
    char_mesh: Option<*mut UObject>,
    flying: bool,
    flight_montage_weak: &mut FWeakObjectPtr,
) {
    let tracked = ue_ui::resolve_weak(g, *flight_montage_weak);
    if !flying {
        if should_stop_flight_anim(false, tracked.is_some()) {
            if let (Some(mesh), Some(montage)) = (char_mesh, tracked) {
                if let Some(anim_inst) = read_mesh_anim_instance(g, mesh) {
                    stop_flight_montage(g, anim_inst, montage);
                }
            }
        }
        *flight_montage_weak = FWeakObjectPtr::INVALID;
        return;
    }

    let Some(mesh) = char_mesh else {
        return;
    };
    let Some(anim_inst) = read_mesh_anim_instance(g, mesh) else {
        return;
    };

    let active = with_mod_call_guard(|| {
        let f = ue_ui::find_fn_on_obj(g, anim_inst, "GetCurrentActiveMontage")?;
        let mut p = ue_ui::DynParams::new();
        p.call(g, anim_inst, f).ok()?;
        p.read_prop::<*mut UObject>(g, f, "ReturnValue")
            .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
    });
    let active_matches_tracked = match (active, tracked) {
        (Some(a), Some(t)) => a == t,
        _ => false,
    };
    if active.is_some() {
        if !active_matches_tracked {
            // Another montage (e.g. Throw/Reload) took over DefaultSlot; yield cleanly.
            *flight_montage_weak = FWeakObjectPtr::INVALID;
        }
        return;
    }
    if tracked.is_some() {
        *flight_montage_weak = FWeakObjectPtr::INVALID;
    }

    let any_playing = with_mod_call_guard(|| {
        ue_ui::find_fn_on_obj(g, anim_inst, "IsAnyMontagePlaying").and_then(|f| {
            let mut p = ue_ui::DynParams::new();
            p.call(g, anim_inst, f).ok()?;
            p.read_prop::<bool>(g, f, "ReturnValue")
        })
    })
    .unwrap_or(false);

    if !should_start_flight_anim(flying, active.is_some(), active_matches_tracked, any_playing) {
        return;
    }

    let Some(anim_seq) = load_ue_asset(g, PATH_FLIGHT_JUMP_LOOP_ANIM) else {
        return;
    };
    let Ok(slot_fname) = fname_from_str(g, FLIGHT_ANIM_SLOT_NAME, EFindName::Add) else {
        return;
    };
    let played = with_mod_call_guard(|| {
        let play_fn = ue_ui::find_fn_on_obj(g, anim_inst, "PlaySlotAnimationAsDynamicMontage")?;
        let mut p = ue_ui::DynParams::new();
        if !write_obj_any(&mut p, g, play_fn, &["Asset"], anim_seq) {
            return None;
        }
        let _ = p.write_prop::<FName>(g, play_fn, "SlotNodeName", slot_fname);
        let _ = write_f32_any(&mut p, g, play_fn, &["BlendInTime"], FLIGHT_ANIM_BLEND_IN_SECS);
        let _ = write_f32_any(&mut p, g, play_fn, &["BlendOutTime"], FLIGHT_ANIM_BLEND_OUT_SECS);
        let _ = write_f32_any(&mut p, g, play_fn, &["InPlayRate"], FLIGHT_ANIM_PLAY_RATE);
        let _ = p.write_prop::<i32>(g, play_fn, "LoopCount", FLIGHT_ANIM_LOOP_COUNT);
        let _ = write_f32_any(&mut p, g, play_fn, &["BlendOutTriggerTime"], -1.0);
        let _ = write_f32_any(&mut p, g, play_fn, &["InTimeToStartMontageAt"], 0.0);
        p.call(g, anim_inst, play_fn).ok()?;
        read_obj_any(&p, g, play_fn, &["ReturnValue"])
            .filter(|ptr| is_readable_range(*ptr as usize, size_of::<UObject>()))
    });
    if let Some(montage) = played {
        *flight_montage_weak = ue_ui::make_weak(g, montage);
    }
}

unsafe fn read_mesh_anim_instance(g: &EngineGlobals, mesh: *mut UObject) -> Option<*mut UObject> {
    with_mod_call_guard(|| {
        let get_ai = ue_ui::find_fn_on_obj(g, mesh, "GetAnimInstance")?;
        let mut p = ue_ui::DynParams::new();
        p.call(g, mesh, get_ai).ok()?;
        p.read_prop::<*mut UObject>(g, get_ai, "ReturnValue")
            .filter(|ptr| !ptr.is_null() && is_readable_range(*ptr as usize, size_of::<UObject>()))
    })
}

unsafe fn stop_flight_montage(
    g: &EngineGlobals,
    anim_inst: *mut UObject,
    montage: *mut UObject,
) {
    with_mod_call_guard(|| {
        if let Some(stop_fn) = ue_ui::find_fn_on_obj(g, anim_inst, "Montage_Stop") {
            let mut p = ue_ui::DynParams::new();
            let _ = write_f32_any(
                &mut p,
                g,
                stop_fn,
                &["InBlendOutTime"],
                FLIGHT_ANIM_BLEND_OUT_SECS,
            );
            let _ = write_obj_any(&mut p, g, stop_fn, &["Montage", "AnimMontage"], montage);
            let _ = p.call(g, anim_inst, stop_fn);
        } else if let Some(stop_slot) = ue_ui::find_fn_on_obj(g, anim_inst, "StopSlotAnimation") {
            if let Ok(slot_fname) = fname_from_str(g, FLIGHT_ANIM_SLOT_NAME, EFindName::Add) {
                let mut p = ue_ui::DynParams::new();
                let _ = write_f32_any(
                    &mut p,
                    g,
                    stop_slot,
                    &["InBlendOutTime"],
                    FLIGHT_ANIM_BLEND_OUT_SECS,
                );
                let _ = p.write_prop::<FName>(g, stop_slot, "SlotNodeName", slot_fname);
                let _ = p.call(g, anim_inst, stop_slot);
            }
        }
    });
}

/// Shared PointLight aura helper used by both the local flying character and remote proxies.
pub unsafe fn sync_flight_aura_light(
    g: &EngineGlobals,
    owner_actor: *mut UObject,
    light_weak: &mut FWeakObjectPtr,
    active: bool,
    boost_blend: f32,
    hidden: bool,
) {
    if !active {
        destroy_flight_aura_light(g, light_weak);
        return;
    }
    if owner_actor.is_null() || !is_readable_range(owner_actor as usize, size_of::<UObject>()) {
        return;
    }

    let spec = lerp_flight_aura_spec(boost_blend);
    let light_actor = if let Some(existing) = ue_ui::resolve_weak(g, *light_weak) {
        existing
    } else if let Some(spawned) = spawn_aura_point_light(g, owner_actor) {
        *light_weak = ue_ui::make_weak(g, spawned);
        spawned
    } else {
        return;
    };

    with_mod_call_guard(|| {
        set_actor_enable_collision(g, light_actor, false);
        set_actor_hidden_in_game(g, light_actor, hidden);
        if let Some(lcomp) = ue_ui::read_obj_prop(g, light_actor, "PointLightComponent")
            .or_else(|| ue_ui::read_obj_prop(g, light_actor, "LightComponent"))
            .or_else(|| ue_ui::read_obj_prop(g, light_actor, "RootComponent"))
        {
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetMobility") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_prop::<u8>(g, f, "NewMobility", 2u8);
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetIntensityUnits") {
                let mut p = ue_ui::DynParams::new();
                let _ = write_u8_any(&mut p, g, f, &["NewIntensityUnits", "IntensityUnits"], 0u8);
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetCastShadows") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bNewValue", false);
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetAttenuationRadius") {
                let mut p = ue_ui::DynParams::new();
                let _ = write_f32_any(
                    &mut p,
                    g,
                    f,
                    &["NewRadius", "NewAttenuationRadius", "NewValue"],
                    spec.radius,
                );
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetLightColor") {
                let mut p = ue_ui::DynParams::new();
                let col = FLinearColor {
                    r: spec.color[0].clamp(0.0, 1.0),
                    g: spec.color[1].clamp(0.0, 1.0),
                    b: spec.color[2].clamp(0.0, 1.0),
                    a: 1.0,
                };
                let _ = p.write_prop::<FLinearColor>(g, f, "NewLightColor", col);
                let _ = p.write_bool(g, f, "bSRGB", true);
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetIntensity") {
                let mut p = ue_ui::DynParams::new();
                let intensity = if hidden { 0.0 } else { spec.intensity };
                let _ = write_f32_any(&mut p, g, f, &["NewIntensity", "Intensity", "NewValue"], intensity);
                let _ = p.call(g, lcomp, f);
            }
            if let Some(f) = ue_ui::find_fn_on_obj(g, lcomp, "SetVisibility") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.write_bool(g, f, "bNewVisibility", !hidden);
                let _ = p.write_bool(g, f, "bPropagateToChildren", false);
                let _ = p.call(g, lcomp, f);
            }
        }
        if let Some(parent_comp) = ue_ui::read_obj_prop(g, owner_actor, "CharacterMesh0")
            .or_else(|| ue_ui::read_obj_prop(g, owner_actor, "Mesh"))
            .or_else(|| ue_ui::read_obj_prop(g, owner_actor, "RootComponent"))
        {
            if let Some(f) = ue_ui::find_fn_on_obj(g, light_actor, "K2_AttachToComponent") {
                if let Ok(sock) = fname_from_str(g, "None", EFindName::Add) {
                    let mut p = ue_ui::DynParams::new();
                    let _ = write_obj_any(&mut p, g, f, &["Parent", "InParent"], parent_comp);
                    let _ = p.write_prop::<FName>(g, f, "SocketName", sock);
                    let _ = p.write_prop::<u8>(g, f, "LocationRule", 2u8);
                    let _ = p.write_prop::<u8>(g, f, "RotationRule", 2u8);
                    let _ = p.write_prop::<u8>(g, f, "ScaleRule", 0u8);
                    let _ = p.write_bool(g, f, "bWeldSimulatedBodies", false);
                    let _ = p.call(g, light_actor, f);
                }
            }
        }
        set_actor_relative_loc_zero(g, light_actor);
    });
}

/// Destroys a flight aura `PointLight` actor if still alive and resets its weak pointer.
pub unsafe fn destroy_flight_aura_light(g: &EngineGlobals, light_weak: &mut FWeakObjectPtr) {
    if let Some(actor) = ue_ui::resolve_weak(g, *light_weak) {
        with_mod_call_guard(|| {
            if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_DestroyActor") {
                let mut p = ue_ui::DynParams::new();
                let _ = p.call(g, actor, f);
            }
        });
    }
    *light_weak = FWeakObjectPtr::INVALID;
}

unsafe fn spawn_aura_point_light(
    g: &EngineGlobals,
    owner_actor: *mut UObject,
) -> Option<*mut UObject> {
    let world = ue_ui::get_live_gworld(g)?;
    let cls = ue_ui::find_or_load_class(g, PATH_FLIGHT_POINT_LIGHT_CLASS);
    if cls.is_null() {
        return None;
    }
    let lib_cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        PATH_BP_LIB_CPP_CDO,
        false,
    );
    if lib_cdo.is_null() {
        return None;
    }
    let begin_fn = ue_ui::find_fn_on_obj(g, lib_cdo, "BeginDeferredSpawn")?;
    let finish_fn = ue_ui::find_fn_on_obj(g, lib_cdo, "FinishDeferredSpawn")?;
    let loc = read_actor_world_loc(g, owner_actor).unwrap_or([0.0; 3]);
    let xf = FTransform {
        rotation: FQuat {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        translation: FVector {
            x: loc[0],
            y: loc[1],
            z: loc[2],
        },
        _pad0: 0.0,
        scale3d: FVector {
            x: 1.0,
            y: 1.0,
            z: 1.0,
        },
        _pad1: 0.0,
    };
    let mut bp = ue_ui::DynParams::new();
    let _ = write_obj_any(
        &mut bp,
        g,
        begin_fn,
        &["WorldContextObject", "WorldContext", "World"],
        world,
    );
    let _ = write_obj_any(&mut bp, g, begin_fn, &["ActorClass", "Class"], cls as *mut UObject);
    let _ = write_transform_any(&mut bp, g, begin_fn, &["SpawnTransform", "Transform"], xf);
    let _ = write_u8_any(
        &mut bp,
        g,
        begin_fn,
        &["CollisionHandlingOverride", "CollisionHandling"],
        1u8,
    );
    bp.call(g, lib_cdo, begin_fn).ok()?;
    let actor = read_obj_any(&bp, g, begin_fn, &["ReturnValue", "Actor"])?;
    if actor.is_null() {
        return None;
    }
    let mut fp = ue_ui::DynParams::new();
    let _ = write_obj_any(&mut fp, g, finish_fn, &["Actor", "Target"], actor);
    let _ = write_transform_any(&mut fp, g, finish_fn, &["SpawnTransform", "Transform"], xf);
    fp.call(g, lib_cdo, finish_fn).ok()?;
    Some(actor)
}

unsafe fn set_character_movement_mode(g: &EngineGlobals, pawn: *mut UObject, mode: u8) {
    let Some(move_comp) = ue_ui::read_obj_prop(g, pawn, "CharMoveComp")
        .or_else(|| ue_ui::read_obj_prop(g, pawn, "CharacterMovement"))
    else {
        return;
    };
    if let Some(f) = ue_ui::find_fn_on_obj(g, move_comp, "SetMovementMode") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop::<u8>(g, f, "NewMovementMode", mode);
        let _ = p.write_prop::<u8>(g, f, "NewCustomMode", 0u8);
        let _ = p.call(g, move_comp, f);
    }
}

unsafe fn write_character_velocity(g: &EngineGlobals, pawn: *mut UObject, vel: [f32; 3]) {
    let Some(comp) = ue_ui::read_obj_prop(g, pawn, "CharMoveComp")
        .or_else(|| ue_ui::read_obj_prop(g, pawn, "CharacterMovement"))
    else {
        return;
    };
    let Some(pool) = global_name_pool(g) else {
        return;
    };
    if let Some(info) = resolve_property_offset(&(*(*comp).class_private).base, pool, "Velocity") {
        let v = FVector {
            x: sanitize_finite(vel[0]) as f64,
            y: sanitize_finite(vel[1]) as f64,
            z: sanitize_finite(vel[2]) as f64,
        };
        core::ptr::write_unaligned((comp as *mut u8).add(info.offset) as *mut FVector, v);
    }
}

unsafe fn read_is_moving_on_ground(g: &EngineGlobals, pawn: *mut UObject) -> bool {
    let Some(comp) = ue_ui::read_obj_prop(g, pawn, "CharMoveComp")
        .or_else(|| ue_ui::read_obj_prop(g, pawn, "CharacterMovement"))
    else {
        return false;
    };
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "IsMovingOnGround") {
        let mut p = ue_ui::DynParams::new();
        if p.call(g, comp, f).is_ok() {
            if let Some(b) = p.read_bool(g, f, "ReturnValue") {
                return b;
            }
        }
    }
    false
}

unsafe fn read_analog_key_state(g: &EngineGlobals, pc: *mut UObject, key_name: &str) -> f32 {
    let Ok(fname) = fname_from_str(g, key_name, EFindName::Find) else {
        return 0.0;
    };
    if fname.is_none() {
        return 0.0;
    }
    let Some(func) = ue_ui::find_fn_on_obj(g, pc, "GetInputAnalogKeyState") else {
        return 0.0;
    };
    let mut p = ue_ui::DynParams::new();
    if !p.write_prop(
        g,
        func,
        "Key",
        FKey {
            key_name: fname,
            ..FKey::default()
        },
    ) {
        return 0.0;
    }
    if p.call(g, pc, func).is_err() {
        return 0.0;
    }
    sanitize_finite(p.read_prop::<f32>(g, func, "ReturnValue").unwrap_or(0.0))
}

unsafe fn read_control_rotation(g: &EngineGlobals, pc: *mut UObject) -> Option<FRotator> {
    let f = ue_ui::find_fn_on_obj(g, pc, "GetControlRotation")?;
    let mut p = ue_ui::DynParams::new();
    p.call(g, pc, f).ok()?;
    p.read_prop::<FRotator>(g, f, "ReturnValue")
}

unsafe fn read_actor_world_loc(g: &EngineGlobals, actor: *mut UObject) -> Option<[f64; 3]> {
    let f = ue_ui::find_fn_on_obj(g, actor, "K2_GetActorLocation")?;
    let mut p = ue_ui::DynParams::new();
    p.call(g, actor, f).ok()?;
    let v = p.read_prop::<FVector>(g, f, "ReturnValue")?;
    Some([v.x, v.y, v.z])
}

unsafe fn read_comp_relative_loc(g: &EngineGlobals, comp: *mut UObject) -> Option<[f64; 3]> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*comp).class_private).base, pool, "RelativeLocation")?;
    let v = core::ptr::read_unaligned((comp as *const u8).add(info.offset) as *const FVector);
    Some([v.x, v.y, v.z])
}

unsafe fn read_comp_relative_rot(g: &EngineGlobals, comp: *mut UObject) -> Option<[f64; 3]> {
    if comp.is_null() || !is_readable_range(comp as usize, size_of::<UObject>()) {
        return None;
    }
    let pool = global_name_pool(g)?;
    let info = resolve_property_offset(&(*(*comp).class_private).base, pool, "RelativeRotation")?;
    let r = core::ptr::read_unaligned((comp as *const u8).add(info.offset) as *const FRotator);
    Some([r.pitch, r.yaw, r.roll])
}

unsafe fn set_comp_relative_loc(g: &EngineGlobals, comp: *mut UObject, loc: [f64; 3]) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "K2_SetRelativeLocation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewLocation",
            FVector {
                x: loc[0],
                y: loc[1],
                z: loc[2],
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        let _ = p.call(g, comp, f);
    }
}

unsafe fn set_comp_relative_rot(g: &EngineGlobals, comp: *mut UObject, rot_pyr: [f64; 3]) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, comp, "K2_SetRelativeRotation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewRotation",
            FRotator {
                pitch: rot_pyr[0],
                yaw: rot_pyr[1],
                roll: rot_pyr[2],
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        let _ = p.call(g, comp, f);
    }
}

unsafe fn set_actor_relative_loc_zero(g: &EngineGlobals, actor: *mut UObject) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_SetActorRelativeLocation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewRelativeLocation",
            FVector {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_actor_enable_collision(g: &EngineGlobals, actor: *mut UObject, enabled: bool) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorEnableCollision") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewActorEnableCollision", enabled);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_actor_hidden_in_game(g: &EngineGlobals, actor: *mut UObject, hidden: bool) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorHiddenInGame") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "bNewHidden", hidden);
        let _ = p.call(g, actor, f);
    }
}

fn normalize_pitch_deg(pitch: f32) -> f32 {
    let mut p = sanitize_finite(pitch) % 360.0;
    if p > 180.0 {
        p -= 360.0;
    } else if p < -180.0 {
        p += 360.0;
    }
    p
}

unsafe fn write_u8_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: u8,
) -> bool {
    names.iter().any(|name| p.write_prop::<u8>(g, func, name, val))
}

unsafe fn write_f32_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: f32,
) -> bool {
    names.iter().any(|name| p.write_prop::<f32>(g, func, name, val))
}

unsafe fn write_obj_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: *mut UObject,
) -> bool {
    names
        .iter()
        .any(|name| p.write_prop::<*mut UObject>(g, func, name, val))
}

unsafe fn write_transform_any(
    p: &mut ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
    val: FTransform,
) -> bool {
    names
        .iter()
        .any(|name| p.write_prop::<FTransform>(g, func, name, val))
}

unsafe fn read_obj_any(
    p: &ue_ui::DynParams,
    g: &EngineGlobals,
    func: *mut UFunction,
    names: &[&str],
) -> Option<*mut UObject> {
    names
        .iter()
        .find_map(|name| p.read_prop::<*mut UObject>(g, func, name))
        .filter(|ptr| !ptr.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> FlightInput {
        FlightInput {
            host_flight_enabled: true,
            move_speed_pct: 100,
            ..FlightInput::default()
        }
    }

    #[test]
    fn toggle_kbm_double_tap_space_and_f_edge_trigger() {
        let mut ctrl = StarlightFlightController::new();

        // Single Space tap does not engage; second tap after >0.32s resets window.
        let s = ctrl.step(FlightInput { jump_kbm: true, ..base_input() }, 0.016);
        assert_eq!(s.action, FlightStepAction::None);
        let _ = ctrl.step(base_input(), 0.20);
        let s = ctrl.step(FlightInput { jump_kbm: true, ..base_input() }, 0.20);
        assert_eq!(s.action, FlightStepAction::None);
        assert!(!ctrl.is_flying());

        // Second tap within 0.32s engages flight.
        let _ = ctrl.step(base_input(), 0.10);
        let s = ctrl.step(FlightInput { jump_kbm: true, ..base_input() }, 0.10);
        assert_eq!(s.action, FlightStepAction::Engaged);
        assert_eq!(s.target_movement_mode, Some(MOVE_FLYING));
        assert_eq!(s.pose_bits, pose_flags::IS_FLYING);

        // Holding F disengages once; keeping F held does not re-engage.
        let _ = ctrl.step(base_input(), 0.05);
        let s = ctrl.step(FlightInput { toggle_f: true, ..base_input() }, 0.05);
        assert_eq!(
            s.action,
            FlightStepAction::Disengaged {
                reason: FlightDisengageReason::UserToggle
            }
        );
        assert_eq!(s.target_movement_mode, Some(MOVE_FALLING));
        assert!(s.reset_mesh && s.destroy_aura_light);
        let s = ctrl.step(FlightInput { toggle_f: true, ..base_input() }, 0.05);
        assert_eq!(s.action, FlightStepAction::None);
        assert!(!ctrl.is_flying());
    }

    #[test]
    fn toggle_controller_double_tap_a_and_l3_r3_chord() {
        let mut ctrl = StarlightFlightController::new();

        // Double-tap A within 0.32s engages.
        let _ = ctrl.step(FlightInput { jump_pad: true, ..base_input() }, 0.016);
        let _ = ctrl.step(base_input(), 0.12);
        let s = ctrl.step(FlightInput { jump_pad: true, ..base_input() }, 0.12);
        assert_eq!(s.action, FlightStepAction::Engaged);
        assert!(ctrl.is_flying());

        // L3+R3 chord disengages without double-firing while held.
        let _ = ctrl.step(base_input(), 0.05);
        let s = ctrl.step(
            FlightInput {
                l3_down: true,
                r3_down: true,
                ..base_input()
            },
            0.05,
        );
        assert_eq!(
            s.action,
            FlightStepAction::Disengaged {
                reason: FlightDisengageReason::UserToggle
            }
        );
        let s = ctrl.step(
            FlightInput {
                l3_down: true,
                r3_down: true,
                ..base_input()
            },
            0.05,
        );
        assert_eq!(s.action, FlightStepAction::None);
    }

    #[test]
    fn swoop_glide_deadzone_aim_lock_and_boost_speed_bank() {
        let mut ctrl = StarlightFlightController::new();
        let _ = ctrl.step(FlightInput { toggle_f: true, ..base_input() }, 0.016);

        // Within +-15 deg pitch deadzone -> zero vertical drift.
        for _ in 0..40 {
            let s = ctrl.step(
                FlightInput {
                    move_forward: 1.0,
                    camera_pitch_deg: 14.0,
                    ..base_input()
                },
                0.05,
            );
            assert!(s.desired_velocity_cm_s[2].abs() < 1e-3);
        }

        // Aim lock zeros pitch drift even at steep look pitch.
        let s = ctrl.step(
            FlightInput {
                move_forward: 1.0,
                camera_pitch_deg: 60.0,
                aiming: true,
                ..base_input()
            },
            0.05,
        );
        assert!(s.desired_velocity_cm_s[2].abs() < 1e-3);

        // Normal forward swoop glide (+45 deg => +30 deg effective @ 0.55x factor).
        for _ in 0..80 {
            let _ = ctrl.step(
                FlightInput {
                    move_forward: 1.0,
                    camera_pitch_deg: 45.0,
                    ..base_input()
                },
                0.05,
            );
        }
        let normal_vz = ctrl.velocity()[2];
        let expected_normal_vz =
            BASE_FLIGHT_SPEED_CM_S * 30.0f32.to_radians().sin() * GLIDE_NORMAL_FACTOR;
        assert!((normal_vz - expected_normal_vz).abs() < 8.0);

        // Boost (LShift) with 200% move speed scales by 2.1x * 2.0 and uses 100% glide.
        let mut boost_out = FlightStepOutput::default();
        for _ in 0..80 {
            boost_out = ctrl.step(
                FlightInput {
                    move_forward: 1.0,
                    camera_pitch_deg: 45.0,
                    boost_kbm: true,
                    move_speed_pct: 200,
                    ..base_input()
                },
                0.05,
            );
        }
        assert!(boost_out.boosting);
        assert_eq!(
            boost_out.pose_bits,
            pose_flags::IS_FLYING | pose_flags::IS_FLIGHT_BOOST
        );
        let expected_vx = BASE_FLIGHT_SPEED_CM_S * 2.0 * FLIGHT_BOOST_MULTIPLIER;
        assert!((boost_out.desired_velocity_cm_s[0] - expected_vx).abs() < 15.0);
        let expected_vz = expected_vx * 30.0f32.to_radians().sin() * GLIDE_BOOST_FACTOR;
        assert!((boost_out.desired_velocity_cm_s[2] - expected_vz).abs() < 15.0);
        assert!((boost_out.mesh_pitch_deg - BOOST_PITCH_TILT_DEG).abs() < 0.5);
        assert!(boost_out.boost_blend > 0.99);

        // Pure right strafe boost hits +14 deg roll bank; left strafe hits -14 deg.
        let (_, roll_r) = compute_flight_bank_deg([0.0, 2000.0, 0.0], 0.0, true);
        let (_, roll_l) = compute_flight_bank_deg([0.0, -2000.0, 0.0], 0.0, true);
        assert!((roll_r - BOOST_MAX_ROLL_BANK_DEG).abs() < 1e-4);
        assert!((roll_l + BOOST_MAX_ROLL_BANK_DEG).abs() < 1e-4);
        let (pitch_g, roll_g) = compute_flight_bank_deg([600.0, 600.0, 0.0], 0.0, false);
        assert!((pitch_g - NORMAL_PITCH_TILT_DEG).abs() < 1e-4);
        assert!((roll_g - NORMAL_MAX_ROLL_BANK_DEG).abs() < 1e-4);
        assert!((NORMAL_PITCH_TILT_DEG - 6.0).abs() < 1e-4);
        assert!((BOOST_PITCH_TILT_DEG - 16.0).abs() < 1e-4);

        // Dynamic flight montage arbitration yields to other montages and stops cleanly.
        assert!(should_start_flight_anim(true, false, false, false));
        assert!(!should_start_flight_anim(true, true, true, true));
        assert!(!should_start_flight_anim(true, true, false, true));
        assert!(!should_start_flight_anim(true, false, false, true));
        assert!(!should_start_flight_anim(false, false, false, false));
        assert!(should_stop_flight_anim(false, true));
        assert!(!should_stop_flight_anim(false, false));
        assert!(!should_stop_flight_anim(true, true));

        // Moving L3 activates boost; stationary L3 descends.
        let s_mov = ctrl.step(
            FlightInput {
                move_forward: 0.8,
                l3_down: true,
                ..base_input()
            },
            0.05,
        );
        assert!(s_mov.boosting);
    }

    #[test]
    fn hover_bob_pause_freeze_auto_land_disengage_and_aura_lerp() {
        let mut ctrl = StarlightFlightController::new();
        let _ = ctrl.step(FlightInput { toggle_f: true, ..base_input() }, 0.016);

        // Idle hover bob peaks near +-3.5cm @ 2.2 rad/s.
        let quarter = core::f32::consts::FRAC_PI_2 / HOVER_BOB_FREQ_RAD_S;
        let s = ctrl.step(base_input(), quarter.min(0.25));
        let mut peak = s.mesh_bob_z_cm.abs();
        for _ in 0..8 {
            let step = ctrl.step(base_input(), 0.15);
            peak = peak.max(step.mesh_bob_z_cm.abs());
        }
        assert!(peak > 3.2 && peak <= HOVER_BOB_AMP_CM + 1e-3);

        // Menu pause freezes velocity without disengaging.
        let _ = ctrl.step(FlightInput { move_forward: 1.0, ..base_input() }, 0.1);
        let paused = ctrl.step(
            FlightInput {
                move_forward: 1.0,
                paused: true,
                ..base_input()
            },
            0.1,
        );
        assert!(paused.flying);
        assert_eq!(paused.desired_velocity_cm_s, [0.0; 3]);
        assert!(!paused.destroy_aura_light);

        // Holding descend (stationary L3) on ground auto-lands after 0.25s.
        let s1 = ctrl.step(
            FlightInput {
                l3_down: true,
                on_ground: true,
                ..base_input()
            },
            0.15,
        );
        assert!(s1.flying);
        let s2 = ctrl.step(
            FlightInput {
                l3_down: true,
                on_ground: true,
                ..base_input()
            },
            0.12,
        );
        assert_eq!(
            s2.action,
            FlightStepAction::Disengaged {
                reason: FlightDisengageReason::AutoLand
            }
        );
        assert_eq!(s2.target_movement_mode, Some(MOVE_FALLING));
        assert!(s2.reset_mesh && s2.destroy_aura_light);

        // Host off, bike, zone change, and leave all force clean disengage.
        for (label, inp, reason) in [
            (
                "host_off",
                FlightInput {
                    host_flight_enabled: false,
                    ..base_input()
                },
                FlightDisengageReason::HostDisabled,
            ),
            (
                "bike",
                FlightInput {
                    in_bike: true,
                    ..base_input()
                },
                FlightDisengageReason::EnteredBike,
            ),
        ] {
            let _ = ctrl.step(FlightInput { toggle_f: true, ..base_input() }, 0.016);
            let out = ctrl.step(inp, 0.016);
            assert_eq!(out.action, FlightStepAction::Disengaged { reason }, "{label}");
            assert_eq!(out.target_movement_mode, Some(MOVE_FALLING));
            assert!(out.reset_mesh && out.destroy_aura_light);
        }

        let _ = ctrl.step(FlightInput { toggle_f: true, ..base_input() }, 0.016);
        assert_eq!(
            ctrl.on_zone_change().action,
            FlightStepAction::Disengaged {
                reason: FlightDisengageReason::ZoneChanged
            }
        );
        // Release toggle_f after on_zone_change() preserves edge tracking.
        let _ = ctrl.step(base_input(), 0.016);
        let _ = ctrl.step(FlightInput { toggle_f: true, ..base_input() }, 0.016);
        assert_eq!(
            ctrl.on_leave_session().action,
            FlightStepAction::Disengaged {
                reason: FlightDisengageReason::LeftSession
            }
        );

        // Aura color/radius/intensity exact endpoints.
        let gold = lerp_flight_aura_spec(0.0);
        let cyan = lerp_flight_aura_spec(1.0);
        assert_eq!(gold.color, FLIGHT_AURA_NORMAL_COLOR);
        assert_eq!(gold.radius, FLIGHT_AURA_NORMAL_RADIUS);
        assert_eq!(gold.intensity, FLIGHT_AURA_NORMAL_INTENSITY);
        assert_eq!(cyan.color, FLIGHT_AURA_BOOST_COLOR);
        assert_eq!(cyan.radius, FLIGHT_AURA_BOOST_RADIUS);
        assert_eq!(cyan.intensity, FLIGHT_AURA_BOOST_INTENSITY);
    }
}

/// Soft HDR color and emissive range for a single sparkle swatch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlightSparkleSwatch {
    pub color: [f32; 3],
    pub peak_ei_hover: f32,
    pub peak_ei_glide: f32,
    pub peak_ei_boost: f32,
}

pub const SPARKLE_SWATCH_GOLD: FlightSparkleSwatch = FlightSparkleSwatch {
    color: [1.00, 0.72, 0.24],
    peak_ei_hover: 3.0,
    peak_ei_glide: 3.8,
    peak_ei_boost: 5.0,
};

pub const SPARKLE_SWATCH_CREAM_GOLD: FlightSparkleSwatch = FlightSparkleSwatch {
    color: [1.00, 0.88, 0.56],
    peak_ei_hover: 2.8,
    peak_ei_glide: 3.5,
    peak_ei_boost: 4.6,
};

pub const SPARKLE_SWATCH_SILVER: FlightSparkleSwatch = FlightSparkleSwatch {
    color: [0.72, 0.84, 1.00],
    peak_ei_hover: 2.8,
    peak_ei_glide: 3.6,
    peak_ei_boost: 4.8,
};

pub const SPARKLE_SWATCH_PALE_ICE: FlightSparkleSwatch = FlightSparkleSwatch {
    color: [0.86, 0.94, 1.00],
    peak_ei_hover: 2.6,
    peak_ei_glide: 3.3,
    peak_ei_boost: 4.4,
};

pub const SPARKLE_RGB_SWATCHES: [FlightSparkleSwatch; 6] = [
    FlightSparkleSwatch {
        color: [1.00, 0.26, 0.34],
        peak_ei_hover: 2.9,
        peak_ei_glide: 3.9,
        peak_ei_boost: 4.8,
    },
    SPARKLE_SWATCH_GOLD,
    FlightSparkleSwatch {
        color: [0.32, 1.00, 0.62],
        peak_ei_hover: 2.9,
        peak_ei_glide: 3.6,
        peak_ei_boost: 4.5,
    },
    FlightSparkleSwatch {
        color: [0.24, 0.82, 1.00],
        peak_ei_hover: 2.9,
        peak_ei_glide: 3.8,
        peak_ei_boost: 4.7,
    },
    FlightSparkleSwatch {
        color: [0.68, 0.34, 1.00],
        peak_ei_hover: 3.0,
        peak_ei_glide: 4.4,
        peak_ei_boost: 5.0,
    },
    FlightSparkleSwatch {
        color: [1.00, 0.36, 0.70],
        peak_ei_hover: 2.9,
        peak_ei_glide: 4.0,
        peak_ei_boost: 4.9,
    },
];

/// Selects the sparkle color swatch for the active flight trail mode.
pub fn pick_sparkle_swatch(mode: FlightMode, color_index: usize) -> Option<FlightSparkleSwatch> {
    match mode {
        FlightMode::Gold => {
            if color_index % 2 == 0 {
                Some(SPARKLE_SWATCH_GOLD)
            } else {
                Some(SPARKLE_SWATCH_CREAM_GOLD)
            }
        }
        FlightMode::Silver => {
            if color_index % 2 == 0 {
                Some(SPARKLE_SWATCH_SILVER)
            } else {
                Some(SPARKLE_SWATCH_PALE_ICE)
            }
        }
        FlightMode::Rgb => Some(SPARKLE_RGB_SWATCHES[color_index % SPARKLE_RGB_SWATCHES.len()]),
        FlightMode::Off | FlightMode::Plain => None,
    }
}

/// Evaluates `(emissive_env, scale_mul)` for a twinkle lifecycle.
/// Rises 0->peak over 18%, shimmers +-15% over 18..45%, decays peak->0 over last 55%.
pub fn eval_sparkle_twinkle(age: f32, lifetime: f32, phase_seed: f32) -> (f32, f32) {
    if !age.is_finite() || !lifetime.is_finite() || lifetime <= 0.0 || age < 0.0 || age >= lifetime
    {
        return (0.0, 0.0);
    }
    let u = (age / lifetime).clamp(0.0, 1.0);
    if u < 0.18 {
        let t = u / 0.18;
        let smooth = t * t * (3.0 - 2.0 * t);
        (smooth, 0.55 + 0.45 * smooth)
    } else if u < 0.45 {
        let shimmer = (1.0 + 0.15 * (u * 24.0 + phase_seed).sin()).clamp(0.85, 1.15);
        (shimmer, 1.0)
    } else {
        let t = (u - 0.45) / 0.55;
        let rem = (1.0 - t).clamp(0.0, 1.0);
        let smooth = rem * rem;
        (smooth, 0.25 + 0.75 * rem)
    }
}

/// Pure-Rust basis calculation matching `UKismetMathLibrary::MakeRotFromZX(to_cam, right)`.
pub fn compute_sparkle_billboard_rot_deg(sparkle_pos: [f32; 3], cam_loc: [f32; 3]) -> [f64; 3] {
    let dx = (cam_loc[0] - sparkle_pos[0]) as f64;
    let dy = (cam_loc[1] - sparkle_pos[1]) as f64;
    let dz = (cam_loc[2] - sparkle_pos[2]) as f64;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if !len.is_finite() || len < 1e-4 {
        return [0.0, 0.0, 0.0];
    }
    let z = [dx / len, dy / len, dz / len];
    // right = normalize(cross((0, 0, 1), to_cam)) with (1, 0, 0) zenith fallback.
    let x = if z[2].abs() > 0.99 {
        let rx = 1.0;
        let proj = rx * z[0];
        let ox = rx - proj * z[0];
        let oy = -proj * z[1];
        let oz = -proj * z[2];
        let olen = (ox * ox + oy * oy + oz * oz).sqrt().max(1e-6);
        [ox / olen, oy / olen, oz / olen]
    } else {
        let cx = -z[1];
        let cy = z[0];
        let clen = (cx * cx + cy * cy).sqrt().max(1e-6);
        [cx / clen, cy / clen, 0.0]
    };
    let y = [
        z[1] * x[2] - z[2] * x[1],
        z[2] * x[0] - z[0] * x[2],
        z[0] * x[1] - z[1] * x[0],
    ];
    let pitch = x[2].clamp(-1.0, 1.0).asin().to_degrees();
    let yaw = x[1].atan2(x[0]).to_degrees();
    let roll = (-y[2]).atan2(z[2]).to_degrees();
    [pitch, yaw, roll]
}

/// Pure-Rust per-slot particle state inside `FlightSparklePool`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SparkleParticleState {
    pub active: bool,
    pub age: f32,
    pub lifetime: f32,
    pub pos: [f32; 3],
    pub vel: [f32; 3],
    pub peak_scale: f32,
    pub peak_emissive: f32,
    pub color: [f32; 3],
    pub phase_seed: f32,
}

#[derive(Debug, Clone, Copy)]
struct SparkleSlot {
    state: SparkleParticleState,
    actor_weak: FWeakObjectPtr,
    mid_weak: FWeakObjectPtr,
    initialized: bool,
}

impl Default for SparkleSlot {
    fn default() -> Self {
        Self {
            state: SparkleParticleState::default(),
            actor_weak: FWeakObjectPtr::INVALID,
            mid_weak: FWeakObjectPtr::INVALID,
            initialized: false,
        }
    }
}

/// Zero-churn reusable billboard sparkle pool driven by `contract:flight_sparkle_spec`.
#[derive(Debug, Clone)]
pub struct FlightSparklePool {
    slots: Vec<SparkleSlot>,
    spawn_accum: f32,
    spawn_cursor: usize,
    color_cursor: usize,
    rng_state: u32,
}

impl FlightSparklePool {
    pub fn new(capacity: usize) -> Self {
        Self {
            slots: vec![SparkleSlot::default(); capacity],
            spawn_accum: 0.0,
            spawn_cursor: 0,
            color_cursor: 0,
            rng_state: 0x5A17_9C31,
        }
    }

    pub fn local() -> Self {
        Self::new(LOCAL_SPARKLE_POOL_SIZE)
    }

    pub fn remote() -> Self {
        Self::new(REMOTE_SPARKLE_POOL_SIZE)
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    #[inline]
    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|s| s.state.active).count()
    }

    #[inline]
    pub fn particle_state(&self, idx: usize) -> Option<SparkleParticleState> {
        self.slots.get(idx).map(|s| s.state)
    }

    pub fn clear_sim(&mut self) {
        for slot in &mut self.slots {
            slot.state = SparkleParticleState::default();
        }
        self.spawn_accum = 0.0;
    }

    fn next_rand_unit(&mut self) -> f32 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng_state = x;
        (x as f32) / (u32::MAX as f32)
    }

    fn next_rand_signed(&mut self) -> f32 {
        self.next_rand_unit() * 2.0 - 1.0
    }

    /// Advances simulation state for active sparkles and emits new glints at subtle cadence.
    pub fn tick_sim(
        &mut self,
        origin_pos: [f32; 3],
        vel_cm_s: [f32; 3],
        mode: FlightMode,
        flying: bool,
        boosting: bool,
        raw_dt: f32,
    ) {
        let dt = sanitize_dt(raw_dt, 0.25);
        for slot in &mut self.slots {
            if !slot.state.active {
                continue;
            }
            slot.state.age += dt;
            if slot.state.age >= slot.state.lifetime {
                slot.state.active = false;
                continue;
            }
            // Gentle air drag and soft float.
            let drag = (-1.35 * dt).exp();
            slot.state.vel[0] *= drag;
            slot.state.vel[1] *= drag;
            slot.state.vel[2] = slot.state.vel[2] * drag - 10.0 * dt;
            slot.state.pos[0] += slot.state.vel[0] * dt;
            slot.state.pos[1] += slot.state.vel[1] * dt;
            slot.state.pos[2] += slot.state.vel[2] * dt;
        }

        if self.slots.is_empty() || !flying || !mode.has_sparkles() {
            self.spawn_accum = 0.0;
            return;
        }

        let speed_sq = sanitize_finite(vel_cm_s[0]).powi(2)
            + sanitize_finite(vel_cm_s[1]).powi(2)
            + sanitize_finite(vel_cm_s[2]).powi(2);
        let gliding = !boosting && speed_sq >= SPARKLE_GLIDE_SPEED_THRESHOLD_CM_S.powi(2);
        let cadence = if boosting {
            SPARKLE_BOOST_CADENCE_SECS
        } else if gliding {
            SPARKLE_GLIDE_CADENCE_SECS
        } else {
            SPARKLE_HOVER_CADENCE_SECS
        };
        self.spawn_accum += dt;
        let mut spawned = 0usize;
        while self.spawn_accum >= cadence && spawned < 3 {
            self.spawn_accum -= cadence;
            self.emit_one(origin_pos, vel_cm_s, mode, gliding, boosting);
            spawned += 1;
        }
        if self.spawn_accum > cadence {
            self.spawn_accum = cadence;
        }
    }

    fn emit_one(
        &mut self,
        origin_pos: [f32; 3],
        vel_cm_s: [f32; 3],
        mode: FlightMode,
        gliding: bool,
        boosting: bool,
    ) {
        let Some(swatch) = pick_sparkle_swatch(mode, self.color_cursor) else {
            return;
        };
        self.color_cursor = self.color_cursor.wrapping_add(1);

        let idx = (0..self.slots.len())
            .map(|o| (self.spawn_cursor + o) % self.slots.len())
            .find(|&i| !self.slots[i].state.active)
            .unwrap_or(self.spawn_cursor % self.slots.len());
        self.spawn_cursor = (idx + 1) % self.slots.len();

        let scatter_x = self.next_rand_signed() * SPARKLE_SCATTER_CM;
        let scatter_y = self.next_rand_signed() * SPARKLE_SCATTER_CM;
        let z_off = -24.0 + self.next_rand_unit() * 62.0;
        let lag = if boosting { -0.055 } else { -0.025 };
        let jitter_scale = self.next_rand_unit();
        let peak_scale = if boosting {
            0.29 + jitter_scale * 0.09
        } else {
            SPARKLE_MIN_SCALE + jitter_scale * 0.09
        }
        .clamp(SPARKLE_MIN_SCALE, SPARKLE_MAX_SCALE);
        let peak_emissive = if boosting {
            swatch.peak_ei_boost
        } else if gliding {
            swatch.peak_ei_glide
        } else {
            swatch.peak_ei_hover
        }
        .clamp(SPARKLE_MIN_PEAK_EMISSIVE, SPARKLE_MAX_PEAK_EMISSIVE);
        let lifetime = if boosting {
            0.85 + self.next_rand_unit() * 0.25
        } else if gliding {
            0.90 + self.next_rand_unit() * 0.30
        } else {
            0.95 + self.next_rand_unit() * 0.30
        };
        let phase_seed = self.next_rand_unit() * core::f32::consts::TAU;
        let drift_x = self.next_rand_signed() * 26.0;
        let drift_y = self.next_rand_signed() * 26.0;
        let drift_z = -6.0 + self.next_rand_unit() * 22.0;

        self.slots[idx].state = SparkleParticleState {
            active: true,
            age: 0.0,
            lifetime,
            pos: [
                sanitize_finite(origin_pos[0]) + scatter_x + sanitize_finite(vel_cm_s[0]) * lag,
                sanitize_finite(origin_pos[1]) + scatter_y + sanitize_finite(vel_cm_s[1]) * lag,
                sanitize_finite(origin_pos[2]) + z_off + sanitize_finite(vel_cm_s[2]) * lag,
            ],
            vel: [drift_x, drift_y, drift_z],
            peak_scale,
            peak_emissive,
            color: swatch.color,
            phase_seed,
        };
    }
}

impl FlightSparklePool {
    /// Ticks sparkle simulation and updates reusable billboard `AStaticMeshActor` instances.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn tick_ue(
        &mut self,
        g: &EngineGlobals,
        origin_pos: [f32; 3],
        vel_cm_s: [f32; 3],
        cam_loc: [f32; 3],
        mode: FlightMode,
        flying: bool,
        boosting: bool,
        hidden: bool,
        dt: f32,
    ) {
        self.tick_sim(origin_pos, vel_cm_s, mode, flying && !hidden, boosting, dt);

        if hidden || (!flying && self.active_count() == 0) {
            for slot in &mut self.slots {
                if let Some(actor) = ue_ui::resolve_weak(g, slot.actor_weak) {
                    with_mod_call_guard(|| set_actor_hidden_in_game(g, actor, true));
                }
            }
            return;
        }

        for idx in 0..self.slots.len() {
            let state = self.slots[idx].state;
            if !state.active {
                if let Some(actor) = ue_ui::resolve_weak(g, self.slots[idx].actor_weak) {
                    with_mod_call_guard(|| {
                        set_actor_hidden_in_game(g, actor, true);
                        if let Some(mid) = ue_ui::resolve_weak(g, self.slots[idx].mid_weak) {
                            set_mid_scalar_param(g, mid, "emissive_Intensity", 0.0);
                        }
                    });
                }
                continue;
            }

            let (emissive_env, scale_mul) =
                eval_sparkle_twinkle(state.age, state.lifetime, state.phase_seed);
            if emissive_env <= 1e-3 || scale_mul <= 1e-3 {
                if let Some(actor) = ue_ui::resolve_weak(g, self.slots[idx].actor_weak) {
                    with_mod_call_guard(|| set_actor_hidden_in_game(g, actor, true));
                }
                continue;
            }

            let actor = if let Some(existing) = ue_ui::resolve_weak(g, self.slots[idx].actor_weak) {
                existing
            } else if let Some(spawned) = spawn_sparkle_plane_actor(g, state.pos) {
                self.slots[idx].actor_weak = ue_ui::make_weak(g, spawned);
                self.slots[idx].initialized = false;
                self.slots[idx].mid_weak = FWeakObjectPtr::INVALID;
                spawned
            } else {
                continue;
            };

            with_mod_call_guard(|| {
                if !self.slots[idx].initialized {
                    let mid = configure_sparkle_actor_and_mid(g, actor);
                    self.slots[idx].mid_weak = mid
                        .map(|m| ue_ui::make_weak(g, m))
                        .unwrap_or(FWeakObjectPtr::INVALID);
                    self.slots[idx].initialized = true;
                }

                let rot = make_billboard_rot_from_zx(g, state.pos, cam_loc);
                set_actor_loc_rot(g, actor, state.pos, rot);
                let s = (state.peak_scale * scale_mul).clamp(0.01, SPARKLE_MAX_SCALE);
                set_actor_scale_3d(g, actor, [s, s, s]);
                set_actor_hidden_in_game(g, actor, false);

                if let Some(mid) = ue_ui::resolve_weak(g, self.slots[idx].mid_weak) {
                    set_mid_vector_param(g, mid, "Color", state.color);
                    let ei = (state.peak_emissive * emissive_env)
                        .clamp(0.0, SPARKLE_MAX_PEAK_EMISSIVE * 1.15);
                    set_mid_scalar_param(g, mid, "emissive_Intensity", ei);
                }
            });
        }
    }

    /// Destroys all pooled sparkle actors and clears simulation state.
    pub unsafe fn destroy_all(&mut self, g: &EngineGlobals) {
        for slot in &mut self.slots {
            if let Some(actor) = ue_ui::resolve_weak(g, slot.actor_weak) {
                with_mod_call_guard(|| {
                    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_DestroyActor") {
                        let mut p = ue_ui::DynParams::new();
                        let _ = p.call(g, actor, f);
                    }
                });
            }
            slot.actor_weak = FWeakObjectPtr::INVALID;
            slot.mid_weak = FWeakObjectPtr::INVALID;
            slot.initialized = false;
            slot.state = SparkleParticleState::default();
        }
        self.spawn_accum = 0.0;
    }
}

unsafe fn spawn_sparkle_plane_actor(g: &EngineGlobals, pos: [f32; 3]) -> Option<*mut UObject> {
    let world = ue_ui::get_live_gworld(g)?;
    let cls = ue_ui::find_or_load_class(g, PATH_SPARKLE_STATIC_MESH_ACTOR_CLASS);
    if cls.is_null() {
        return None;
    }
    let lib_cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        PATH_BP_LIB_CPP_CDO,
        false,
    );
    if lib_cdo.is_null() {
        return None;
    }
    let begin_fn = ue_ui::find_fn_on_obj(g, lib_cdo, "BeginDeferredSpawn")?;
    let finish_fn = ue_ui::find_fn_on_obj(g, lib_cdo, "FinishDeferredSpawn")?;
    let xf = FTransform {
        rotation: FQuat {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        translation: FVector {
            x: sanitize_finite(pos[0]) as f64,
            y: sanitize_finite(pos[1]) as f64,
            z: sanitize_finite(pos[2]) as f64,
        },
        _pad0: 0.0,
        scale3d: FVector {
            x: 0.16,
            y: 0.16,
            z: 0.16,
        },
        _pad1: 0.0,
    };
    let mut bp = ue_ui::DynParams::new();
    let _ = write_obj_any(
        &mut bp,
        g,
        begin_fn,
        &["WorldContextObject", "WorldContext", "World"],
        world,
    );
    let _ = write_obj_any(&mut bp, g, begin_fn, &["ActorClass", "Class"], cls as *mut UObject);
    let _ = write_transform_any(&mut bp, g, begin_fn, &["SpawnTransform", "Transform"], xf);
    let _ = write_u8_any(
        &mut bp,
        g,
        begin_fn,
        &["CollisionHandlingOverride", "CollisionHandling"],
        1u8,
    );
    bp.call(g, lib_cdo, begin_fn).ok()?;
    let actor = read_obj_any(&bp, g, begin_fn, &["ReturnValue", "Actor"])?;
    if actor.is_null() {
        return None;
    }
    let mut fp = ue_ui::DynParams::new();
    let _ = write_obj_any(&mut fp, g, finish_fn, &["Actor", "Target"], actor);
    let _ = write_transform_any(&mut fp, g, finish_fn, &["SpawnTransform", "Transform"], xf);
    fp.call(g, lib_cdo, finish_fn).ok()?;
    Some(actor)
}

unsafe fn configure_sparkle_actor_and_mid(
    g: &EngineGlobals,
    actor: *mut UObject,
) -> Option<*mut UObject> {
    set_actor_enable_collision(g, actor, false);
    let smc = ue_ui::read_obj_prop(g, actor, "StaticMeshComponent")
        .or_else(|| ue_ui::read_obj_prop(g, actor, "RootComponent"))?;

    if let Some(f) = ue_ui::find_fn_on_obj(g, smc, "SetMobility") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop::<u8>(g, f, "NewMobility", 2u8); // Movable before SetStaticMesh
        let _ = p.call(g, smc, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, smc, "SetCollisionEnabled") {
        let mut p = ue_ui::DynParams::new();
        let _ = write_u8_any(&mut p, g, f, &["NewType", "NewCollisionEnabled"], 0u8);
        let _ = p.call(g, smc, f);
    }
    if let Some(f) = ue_ui::find_fn_on_obj(g, smc, "SetCastShadow") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_bool(g, f, "NewCastShadow", false);
        let _ = p.write_bool(g, f, "bNewCastShadow", false);
        let _ = p.call(g, smc, f);
    }
    if let Some(plane_mesh) = load_ue_asset(g, PATH_SPARKLE_PLANE_MESH) {
        if let Some(f) = ue_ui::find_fn_on_obj(g, smc, "SetStaticMesh") {
            let mut p = ue_ui::DynParams::new();
            let _ = write_obj_any(&mut p, g, f, &["NewMesh", "InMesh"], plane_mesh);
            let _ = p.call(g, smc, f);
        }
    }

    let base_mat = load_ue_asset(g, PATH_SPARKLE_MATERIAL)?;
    let create_mid = ue_ui::find_fn_on_obj(g, smc, "CreateDynamicMaterialInstance")?;
    let mut mp = ue_ui::DynParams::new();
    let _ = mp.write_prop(g, create_mid, "ElementIndex", 0i32);
    let _ = write_obj_any(&mut mp, g, create_mid, &["SourceMaterial", "Parent"], base_mat);
    mp.call(g, smc, create_mid).ok()?;
    let mid = mp
        .read_prop::<*mut UObject>(g, create_mid, "ReturnValue")
        .filter(|ptr| !ptr.is_null())?;

    if let Some(mask_tex) = load_ue_asset(g, PATH_SPARKLE_MASK_TEX) {
        set_mid_texture_param(g, mid, "Mask", mask_tex);
    }
    set_mid_scalar_param(g, mid, "Dissolve", SPARKLE_DISSOLVE);
    set_mid_scalar_param(g, mid, "Distor_Intensity", SPARKLE_DISTOR_INTENSITY);
    set_mid_scalar_param(g, mid, "DepthFade", SPARKLE_DEPTH_FADE);
    set_mid_scalar_param(g, mid, "Mask_Multi", SPARKLE_MASK_MULTI);
    set_mid_scalar_param(g, mid, "Noises_OpacityBoost", SPARKLE_NOISES_OPACITY_BOOST);
    set_mid_scalar_param(g, mid, "emissive_Intensity", 0.0);
    Some(mid)
}

unsafe fn load_ue_asset(g: &EngineGlobals, path: &str) -> Option<*mut UObject> {
    let found = static_find_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path, false);
    if !found.is_null() {
        return Some(found);
    }
    let loaded = static_load_object(g, core::ptr::null_mut(), core::ptr::null_mut(), path);
    if loaded.is_null() {
        None
    } else {
        Some(loaded)
    }
}

unsafe fn make_billboard_rot_from_zx(
    g: &EngineGlobals,
    sparkle_pos: [f32; 3],
    cam_loc: [f32; 3],
) -> [f64; 3] {
    let dx = (cam_loc[0] - sparkle_pos[0]) as f64;
    let dy = (cam_loc[1] - sparkle_pos[1]) as f64;
    let dz = (cam_loc[2] - sparkle_pos[2]) as f64;
    let len = (dx * dx + dy * dy + dz * dz).sqrt();
    if !len.is_finite() || len < 1e-4 {
        return [0.0, 0.0, 0.0];
    }
    let z = [dx / len, dy / len, dz / len];
    let right = if z[2].abs() > 0.99 {
        [1.0, 0.0, 0.0]
    } else {
        let cx = -z[1];
        let cy = z[0];
        let clen = (cx * cx + cy * cy).sqrt().max(1e-6);
        [cx / clen, cy / clen, 0.0]
    };

    let math_cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        PATH_KISMET_MATH_LIBRARY_CDO,
        false,
    );
    if !math_cdo.is_null() {
        if let Some(f) = ue_ui::find_fn_on_obj(g, math_cdo, "MakeRotFromZX") {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop(g, f, "Z", FVector { x: z[0], y: z[1], z: z[2] });
            let _ = p.write_prop(g, f, "X", FVector { x: right[0], y: right[1], z: right[2] });
            if p.call(g, math_cdo, f).is_ok() {
                if let Some(rot) = p.read_prop::<FRotator>(g, f, "ReturnValue") {
                    return [rot.pitch, rot.yaw, rot.roll];
                }
            }
        }
    }
    compute_sparkle_billboard_rot_deg(sparkle_pos, cam_loc)
}

unsafe fn set_actor_loc_rot(
    g: &EngineGlobals,
    actor: *mut UObject,
    pos: [f32; 3],
    rot_pyr: [f64; 3],
) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "K2_SetActorLocationAndRotation") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewLocation",
            FVector {
                x: sanitize_finite(pos[0]) as f64,
                y: sanitize_finite(pos[1]) as f64,
                z: sanitize_finite(pos[2]) as f64,
            },
        );
        let _ = p.write_prop(
            g,
            f,
            "NewRotation",
            FRotator {
                pitch: rot_pyr[0],
                yaw: rot_pyr[1],
                roll: rot_pyr[2],
            },
        );
        let _ = p.write_bool(g, f, "bSweep", false);
        let _ = p.write_bool(g, f, "bTeleport", true);
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_actor_scale_3d(g: &EngineGlobals, actor: *mut UObject, scale: [f32; 3]) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, actor, "SetActorScale3D") {
        let mut p = ue_ui::DynParams::new();
        let _ = p.write_prop(
            g,
            f,
            "NewScale3D",
            FVector {
                x: sanitize_finite(scale[0]) as f64,
                y: sanitize_finite(scale[1]) as f64,
                z: sanitize_finite(scale[2]) as f64,
            },
        );
        let _ = p.call(g, actor, f);
    }
}

unsafe fn set_mid_scalar_param(g: &EngineGlobals, mid: *mut UObject, param: &str, value: f32) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, mid, "SetScalarParameterValue") {
        if let Ok(fnm) = fname_from_str(g, param, EFindName::Add) {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop::<FName>(g, f, "ParameterName", fnm);
            let _ = p.write_prop::<f32>(g, f, "Value", value);
            let _ = p.call(g, mid, f);
        }
    }
}

unsafe fn set_mid_vector_param(g: &EngineGlobals, mid: *mut UObject, param: &str, rgb: [f32; 3]) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, mid, "SetVectorParameterValue") {
        if let Ok(fnm) = fname_from_str(g, param, EFindName::Add) {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop::<FName>(g, f, "ParameterName", fnm);
            let _ = p.write_prop::<FLinearColor>(
                g,
                f,
                "Value",
                FLinearColor {
                    r: rgb[0].clamp(0.0, 1.0),
                    g: rgb[1].clamp(0.0, 1.0),
                    b: rgb[2].clamp(0.0, 1.0),
                    a: 1.0,
                },
            );
            let _ = p.call(g, mid, f);
        }
    }
}

unsafe fn set_mid_texture_param(
    g: &EngineGlobals,
    mid: *mut UObject,
    param: &str,
    tex: *mut UObject,
) {
    if let Some(f) = ue_ui::find_fn_on_obj(g, mid, "SetTextureParameterValue") {
        if let Ok(fnm) = fname_from_str(g, param, EFindName::Add) {
            let mut p = ue_ui::DynParams::new();
            let _ = p.write_prop::<FName>(g, f, "ParameterName", fnm);
            let _ = write_obj_any(&mut p, g, f, &["Value", "Texture"], tex);
            let _ = p.call(g, mid, f);
        }
    }
}

#[cfg(test)]
mod sparkle_tests {
    use super::*;

    #[test]
    fn subtle_aura_constants_stay_soft_relative_to_string_lights() {
        assert!((FLIGHT_AURA_NORMAL_INTENSITY - 2.2).abs() < 1e-4);
        assert!((FLIGHT_AURA_NORMAL_RADIUS - 240.0).abs() < 1e-4);
        assert!((FLIGHT_AURA_BOOST_INTENSITY - 3.8).abs() < 1e-4);
        assert!((FLIGHT_AURA_BOOST_RADIUS - 320.0).abs() < 1e-4);
        assert!(FLIGHT_AURA_BOOST_INTENSITY < 10.0);
    }

    #[test]
    fn sparkle_twinkle_envelope_and_billboard_basis() {
        assert_eq!(eval_sparkle_twinkle(-0.1, 1.0, 0.0), (0.0, 0.0));
        assert_eq!(eval_sparkle_twinkle(1.0, 1.0, 0.0), (0.0, 0.0));

        // Attack ramp 0 -> peak over first 18%, scale 0.55 -> 1.0.
        let (e0, s0) = eval_sparkle_twinkle(0.0, 1.0, 0.0);
        assert!(e0.abs() < 1e-5 && (s0 - 0.55).abs() < 1e-5);
        let (e_mid, s_mid) = eval_sparkle_twinkle(0.18, 1.0, 0.0);
        assert!(e_mid >= 0.85 && e_mid <= 1.15 && (s_mid - 1.0).abs() < 1e-4);

        // Shimmer plateau stays within +-15%.
        for k in 18..45 {
            let (e, s) = eval_sparkle_twinkle(k as f32 / 100.0, 1.0, 1.23);
            assert!((0.85..=1.15).contains(&e));
            assert!((s - 1.0).abs() < 1e-4);
        }

        // Decay approaches 0 emissive and 0.25 scale near lifetime end.
        let (e_end, s_end) = eval_sparkle_twinkle(0.99, 1.0, 0.0);
        assert!(e_end < 0.01 && s_end > 0.25 && s_end < 0.28);

        // Billboard rotation handles horizontal and zenith camera angles cleanly.
        let h_rot = compute_sparkle_billboard_rot_deg([0.0, 0.0, 100.0], [200.0, 0.0, 100.0]);
        let v_rot = compute_sparkle_billboard_rot_deg([0.0, 0.0, 100.0], [0.0, 0.0, 500.0]);
        assert!(h_rot.iter().all(|v| v.is_finite()));
        assert!(v_rot.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn sparkle_pool_capacities_cadence_palettes_and_teardown() {
        let mut local = FlightSparklePool::local();
        let mut remote = FlightSparklePool::remote();
        assert_eq!(local.capacity(), LOCAL_SPARKLE_POOL_SIZE);
        assert_eq!(remote.capacity(), REMOTE_SPARKLE_POOL_SIZE);

        // Plain and Off emit zero sparkles.
        for mode in [FlightMode::Off, FlightMode::Plain] {
            for _ in 0..20 {
                local.tick_sim([0.0; 3], [0.0; 3], mode, true, true, 0.1);
            }
            assert_eq!(local.active_count(), 0);
        }

        // Gold hover cadence fills softly and caps strictly at pool capacity.
        for _ in 0..10 {
            local.tick_sim([0.0, 0.0, 100.0], [0.0; 3], FlightMode::Gold, true, false, 0.1);
        }
        assert!(local.active_count() >= 4 && local.active_count() <= 8);
        for i in 0..local.capacity() {
            if let Some(st) = local.particle_state(i) {
                if st.active {
                    assert!(
                        st.color == SPARKLE_SWATCH_GOLD.color
                            || st.color == SPARKLE_SWATCH_CREAM_GOLD.color
                    );
                    assert!(st.peak_emissive >= SPARKLE_MIN_PEAK_EMISSIVE);
                    assert!(st.peak_emissive <= SPARKLE_MAX_PEAK_EMISSIVE);
                    assert!(st.peak_scale >= SPARKLE_MIN_SCALE && st.peak_scale <= SPARKLE_MAX_SCALE);
                    assert!(st.lifetime >= 0.85 && st.lifetime <= 1.25);
                }
            }
        }

        // Boost emits faster and stays within REMOTE capacity cap.
        for _ in 0..30 {
            remote.tick_sim(
                [10.0, 20.0, 100.0],
                [900.0, 0.0, 0.0],
                FlightMode::Rgb,
                true,
                true,
                0.08,
            );
        }
        assert!(remote.active_count() > 0 && remote.active_count() <= REMOTE_SPARKLE_POOL_SIZE);
        assert_eq!(pick_sparkle_swatch(FlightMode::Gold, 0), Some(SPARKLE_SWATCH_GOLD));
        assert_eq!(pick_sparkle_swatch(FlightMode::Gold, 1), Some(SPARKLE_SWATCH_CREAM_GOLD));
        assert_eq!(pick_sparkle_swatch(FlightMode::Silver, 0), Some(SPARKLE_SWATCH_SILVER));
        assert_eq!(pick_sparkle_swatch(FlightMode::Silver, 1), Some(SPARKLE_SWATCH_PALE_ICE));
        let rgb_colors: Vec<[f32; 3]> = (0..6)
            .filter_map(|i| pick_sparkle_swatch(FlightMode::Rgb, i).map(|s| s.color))
            .collect();
        assert_eq!(rgb_colors.len(), 6);
        assert!(SPARKLE_RGB_SWATCHES.iter().all(|s| {
            s.peak_ei_hover >= SPARKLE_MIN_PEAK_EMISSIVE
                && s.peak_ei_hover <= SPARKLE_MAX_PEAK_EMISSIVE
                && s.peak_ei_glide >= SPARKLE_MIN_PEAK_EMISSIVE
                && s.peak_ei_glide <= SPARKLE_MAX_PEAK_EMISSIVE
                && s.peak_ei_boost >= SPARKLE_MIN_PEAK_EMISSIVE
                && s.peak_ei_boost <= SPARKLE_MAX_PEAK_EMISSIVE
        }));
        assert!(SPARKLE_MAX_PEAK_EMISSIVE <= 5.0);
        assert!((SPARKLE_MIN_SCALE - 0.24).abs() < 1e-4 && (SPARKLE_MAX_SCALE - 0.38).abs() < 1e-4);

        // Clear sim drops every active particle cleanly.
        remote.clear_sim();
        assert_eq!(remote.active_count(), 0);
    }
}
