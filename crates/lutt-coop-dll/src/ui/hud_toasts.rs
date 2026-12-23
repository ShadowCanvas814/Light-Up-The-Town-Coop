//! Native `UI_QuickMessage_C` co-op toasts (with Night-Sky midnight-glass fallback pill)
//! and pooled 2..8-player `UI_PlayerHUD_C` world-projected nametag badges.

use std::collections::VecDeque;

use lutt_protocol::PeerId;
use lutt_ue5::{slate_visibility, text_justify, EngineGlobals, FLinearColor, FWeakObjectPtr};
use serde::Serialize;

use crate::ui::registry::{
    color_amber, color_coral, color_mint, ue_ui, COLOR_DIVIDER, COLOR_SKY_BLUE,
    COLOR_TEXT_ESPRESSO, COLOR_TEXT_STARLIGHT, COLOR_TEXT_WARM_GOLD, COLOR_TWILIGHT_CARD,
    PATH_MAT_BORDER_MAPNAME, PATH_MAT_BORDER_TEXTBG, SFX_POP,
};

pub const MAX_TOAST_QUEUE: usize = 16;
/// Maximum queued toasts retained when rapid Sandbox/Summon actions fire so stale alerts never
/// linger sequentially for 20+ seconds.
pub const MAX_SANDBOX_QUEUED_TOASTS: usize = 3;
pub const DEFAULT_TOAST_SECS: f32 = 3.5;
pub const MAX_NAMETAG_SLOTS: usize = 8;
pub const MAX_NAMETAG_NAME_CHARS: usize = 24;
pub const MAX_TOAST_NAME_CHARS: usize = 32;
pub const MAX_TOAST_MESSAGE_CHARS: usize = 180;
pub const NAMETAG_MIN_WIDTH: f64 = 140.0;
pub const NAMETAG_MAX_WIDTH: f64 = 260.0;
pub const NAMETAG_HEIGHT: f64 = 32.0;
pub const NAMETAG_EDGE_MARGIN: f64 = 16.0;
pub const NAMETAG_OVERLAP_PAD_X: f64 = 4.0;
pub const NAMETAG_OVERLAP_PAD_Y: f64 = 4.0;
pub const TOAST_MIN_WIDTH: f64 = 380.0;
pub const TOAST_MAX_WIDTH: f64 = 1140.0;

#[inline]
fn is_bidi_or_control(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{061C}'
                | '\u{FEFF}'
                | '\u{2028}'
                | '\u{2029}'
        )
}

/// Sanitizes a Steam / LAN display name against control characters, Unicode bidirectional
/// override/isolate spoofing (`U+202A..202E`, `U+2066..2069`, `U+200E`, `U+200F`, `U+061C`),
/// and unbounded lengths while truncating cleanly on UTF-8 `char` boundaries.
pub fn sanitize_display_name(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut cleaned = String::with_capacity(raw.len().min(max_chars * 4));
    let mut prev_space = true;
    for c in raw.chars() {
        if matches!(c, '\r' | '\n' | '\t') || c.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
            continue;
        }
        if is_bidi_or_control(c) {
            continue;
        }
        cleaned.push(c);
        prev_space = false;
    }
    let trimmed = cleaned.trim();
    let mut out: String = trimmed.chars().take(max_chars).collect();
    while out.ends_with('\u{200D}') || out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Sanitizes general HUD toast text (stripping bidi overrides and control characters and bounding
/// total visible length cleanly on UTF-8 `char` boundaries).
pub fn sanitize_toast_text(raw: &str) -> String {
    sanitize_display_name(raw, MAX_TOAST_MESSAGE_CHARS)
}

/// Computes the sanitized nametag badge label and clamped logical width (`140..=260 px`) so
/// long, CJK, ZWJ-emoji, or bidi-spoofed Steam names cannot overflow the HUD badge.
pub fn compute_nametag_badge_layout(display_name: &str, is_host: bool) -> (String, f64) {
    let clean = sanitize_display_name(display_name, MAX_NAMETAG_NAME_CHARS);
    let shown = if clean.is_empty() {
        if is_host {
            "Host".to_string()
        } else {
            "Player".to_string()
        }
    } else {
        clean
    };
    let badge_text = if is_host {
        format!("[HOST] {shown}")
    } else {
        shown
    };
    let visual_units: f64 = badge_text
        .chars()
        .map(|c| if (c as u32) >= 0x1100 { 1.6 } else { 1.0 })
        .sum();
    let badge_w = (visual_units * 9.5 + 32.0).clamp(NAMETAG_MIN_WIDTH, NAMETAG_MAX_WIDTH);
    (badge_text, badge_w)
}

/// Axis-aligned logical-canvas rectangle for a single world-projected HUD nametag pill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NametagRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[inline]
fn nametag_rects_collide(a: &NametagRect, b: &NametagRect, pad_x: f64, pad_y: f64) -> bool {
    const EPS: f64 = 1e-6;
    a.x + EPS < b.x + b.w + pad_x
        && b.x + EPS < a.x + a.w + pad_x
        && a.y + EPS < b.y + b.h + pad_y
        && b.y + EPS < a.y + a.h + pad_y
}

/// Resolves 2D screen-space overlaps among visible world-projected nametag pills (`<= 8` slots).
///
/// Pills are processed bottom-up (`y` descending, so closer foreground players stay anchored over
/// their heads) with deterministic tie-breaking (`x` ascending, then original index). Colliding
/// pills are nudged upward above their blocker (`blocker.y - h - 4.0`) while remaining clamped
/// within `[16.0, canvas_h - h - 16.0]`. If upward stacking hits the top edge margin (`16.0`),
/// it falls back to stacking cleanly downward below placed blockers so dense 4P-8P clusters near
/// the top edge still never occlude one another.
pub fn resolve_nametag_overlaps(rects: &mut [NametagRect], canvas_w: f64, canvas_h: f64) {
    if rects.is_empty() {
        return;
    }
    let safe_w = if canvas_w.is_finite() {
        canvas_w.max(NAMETAG_EDGE_MARGIN * 2.0)
    } else {
        1920.0
    };
    let safe_h = if canvas_h.is_finite() {
        canvas_h.max(NAMETAG_EDGE_MARGIN * 2.0)
    } else {
        1080.0
    };

    for r in rects.iter_mut() {
        let w = if r.w.is_finite() && r.w > 0.0 {
            r.w
        } else {
            NAMETAG_MIN_WIDTH
        };
        let h = if r.h.is_finite() && r.h > 0.0 {
            r.h
        } else {
            NAMETAG_HEIGHT
        };
        let max_x = (safe_w - w - NAMETAG_EDGE_MARGIN).max(NAMETAG_EDGE_MARGIN);
        let max_y = (safe_h - h - NAMETAG_EDGE_MARGIN).max(NAMETAG_EDGE_MARGIN);
        r.w = w;
        r.h = h;
        r.x = if r.x.is_finite() {
            r.x
        } else {
            NAMETAG_EDGE_MARGIN
        }
        .clamp(NAMETAG_EDGE_MARGIN, max_x);
        r.y = if r.y.is_finite() {
            r.y
        } else {
            NAMETAG_EDGE_MARGIN
        }
        .clamp(NAMETAG_EDGE_MARGIN, max_y);
    }

    if rects.len() <= 1 {
        return;
    }

    let mut order: Vec<usize> = (0..rects.len()).collect();
    order.sort_by(|&ia, &ib| {
        rects[ib]
            .y
            .total_cmp(&rects[ia].y)
            .then_with(|| rects[ia].x.total_cmp(&rects[ib].x))
            .then_with(|| ia.cmp(&ib))
    });

    let mut placed: Vec<NametagRect> = Vec::with_capacity(rects.len());
    for idx in order {
        let orig = rects[idx];
        let min_y = NAMETAG_EDGE_MARGIN;
        let max_y = (safe_h - orig.h - NAMETAG_EDGE_MARGIN).max(min_y);

        // 1. Primary pass: nudge colliding pill upward above the highest overlapping blocker.
        let mut up_cand = orig;
        let mut up_ok = true;
        for _ in 0..=placed.len() {
            let mut min_blocker_y: Option<f64> = None;
            for p in &placed {
                if nametag_rects_collide(
                    &up_cand,
                    p,
                    NAMETAG_OVERLAP_PAD_X,
                    NAMETAG_OVERLAP_PAD_Y,
                ) {
                    min_blocker_y = Some(match min_blocker_y {
                        Some(cur) => cur.min(p.y),
                        None => p.y,
                    });
                }
            }
            let Some(blocker_y) = min_blocker_y else {
                break;
            };
            let next_y = blocker_y - up_cand.h - NAMETAG_OVERLAP_PAD_Y;
            if next_y < min_y {
                up_ok = false;
                break;
            }
            up_cand.y = next_y;
        }
        if up_ok
            && placed.iter().any(|p| {
                nametag_rects_collide(&up_cand, p, NAMETAG_OVERLAP_PAD_X, NAMETAG_OVERLAP_PAD_Y)
            })
        {
            up_ok = false;
        }

        let resolved = if up_ok {
            up_cand
        } else {
            // 2. Ceiling fallback: stack downward below placed blockers when near top edge.
            let mut down_cand = orig;
            let mut down_ok = true;
            for _ in 0..=placed.len() {
                let mut max_blocker_bottom: Option<f64> = None;
                for p in &placed {
                    if nametag_rects_collide(
                        &down_cand,
                        p,
                        NAMETAG_OVERLAP_PAD_X,
                        NAMETAG_OVERLAP_PAD_Y,
                    ) {
                        let bottom = p.y + p.h;
                        max_blocker_bottom = Some(match max_blocker_bottom {
                            Some(cur) => cur.max(bottom),
                            None => bottom,
                        });
                    }
                }
                let Some(blocker_bottom) = max_blocker_bottom else {
                    break;
                };
                let next_y = blocker_bottom + NAMETAG_OVERLAP_PAD_Y;
                if next_y > max_y {
                    down_ok = false;
                    break;
                }
                down_cand.y = next_y;
            }
            if down_ok
                && placed.iter().any(|p| {
                    nametag_rects_collide(
                        &down_cand,
                        p,
                        NAMETAG_OVERLAP_PAD_X,
                        NAMETAG_OVERLAP_PAD_Y,
                    )
                })
            {
                down_ok = false;
            }

            if down_ok {
                down_cand
            } else {
                NametagRect {
                    y: up_cand.y.clamp(min_y, max_y),
                    ..orig
                }
            }
        };

        rects[idx] = resolved;
        placed.push(resolved);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Vote,
}

impl ToastKind {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "success" | "ok" | "mint" => Self::Success,
            "warn" | "warning" | "error" | "coral" => Self::Warning,
            "vote" | "cutscene" => Self::Vote,
            _ => Self::Info,
        }
    }

    pub fn accent_color(self) -> FLinearColor {
        match self {
            Self::Info => COLOR_TEXT_WARM_GOLD,
            Self::Success => color_mint(1.0),
            Self::Warning => color_coral(1.0),
            Self::Vote => COLOR_SKY_BLUE,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ActiveToast {
    pub message: String,
    pub kind: ToastKind,
    pub remaining_secs: f32,
    pub total_secs: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToastsSnapshot {
    pub active: Option<ActiveToast>,
    pub queued_count: usize,
    pub total_shown: u64,
    pub native_quick_message_calls: u64,
    pub fallback_pill_mounted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToastPillLayout {
    pub bg_x: f64,
    pub bg_y: f64,
    pub bg_w: f64,
    pub bg_h: f64,
    pub accent_x: f64,
    pub accent_y: f64,
    pub accent_w: f64,
    pub accent_h: f64,
    pub label_x: f64,
    pub label_y: f64,
    pub label_w: f64,
    pub label_h: f64,
}

/// Computes centered dynamic toast pill geometry in logical `1920x1080` UMG canvas coordinates so
/// short messages stay compact and long messages expand cleanly (and wrap to 2 lines if >84 chars)
/// without ever overflowing left/right pill borders.
pub fn compute_toast_pill_layout(message: &str) -> ToastPillLayout {
    let clean = sanitize_toast_text(message);
    let visual_units: f64 = clean
        .chars()
        .map(|c| if (c as u32) >= 0x1100 { 1.6 } else { 1.0 })
        .sum();
    let est_text_w = visual_units * 10.6 + 24.0;
    let bg_w = (est_text_w + 52.0).clamp(TOAST_MIN_WIDTH, TOAST_MAX_WIDTH);
    let two_line = est_text_w > (bg_w - 52.0);
    let bg_h = if two_line { 76.0 } else { 52.0 };
    let bg_x = (1920.0 - bg_w) * 0.5;
    let bg_y = 24.0;
    let accent_x = bg_x + 20.0;
    let accent_y = bg_y + 10.0;
    let accent_w = 5.0;
    let accent_h = bg_h - 20.0;
    let label_x = bg_x + 34.0;
    let label_w = (bg_w - 54.0).max(200.0);
    let label_h = if two_line { 56.0 } else { 32.0 };
    let label_y = bg_y + (bg_h - label_h) * 0.5;
    ToastPillLayout {
        bg_x,
        bg_y,
        bg_w,
        bg_h,
        accent_x,
        accent_y,
        accent_w,
        accent_h,
        label_x,
        label_y,
        label_w,
        label_h,
    }
}

/// Computes the screen-space `(x, y, w, h)` rect of the Top-Center anchored Toast Pill
/// (`Anchors(0.5, 0.0)-(0.5, 0.0)`, `Alignment(0.5, 0.0)`, `Position(0.0, layout.bg_y)`)
/// inside any logical viewport width (`1728`, `1920`, `2580`, `3840`, etc.).
pub fn toast_pill_rect_in_viewport(layout: ToastPillLayout, logical_w: f64) -> (f64, f64, f64, f64) {
    (
        logical_w * 0.5 - layout.bg_w * 0.5,
        layout.bg_y,
        layout.bg_w,
        layout.bg_h,
    )
}

/// Converts physical viewport coordinates (from `ProjectWorldLocationToScreen`) into logical
/// UMG Canvas coordinates using `UWidgetLayoutLibrary::GetViewportScale`.
#[inline]
pub fn physical_to_umg_canvas(phys: [f32; 2], dpi_scale: f32) -> [f32; 2] {
    let s = if dpi_scale.is_finite() && dpi_scale > 0.1 {
        dpi_scale
    } else {
        1.0
    };
    [phys[0] / s, phys[1] / s]
}

/// Returns `true` for transient peer join/leave/session status toasts that should be
/// superseded immediately when newer membership events or session teardown occur.
pub fn is_peer_session_toast(msg: &str) -> bool {
    let lower = msg.trim().to_ascii_lowercase();
    lower.contains("joined the town")
        || (lower.starts_with("joined ") && lower.contains("'s town"))
        || lower.contains(" left (")
        || lower.starts_with("left co-op session")
        || lower.starts_with("left multiplayer lobby")
        || lower.starts_with("kicked ")
        || lower.starts_with("banned ")
        || lower.starts_with("removed from session")
}

/// Returns `true` for in-flight travel progress toasts (`"Traveling to ..."`,
/// `"Following Host to ..."`) that become stale once the destination zone settles.
pub fn is_travel_progress_toast(msg: &str) -> bool {
    let lower = msg.trim().to_ascii_lowercase();
    lower.starts_with("traveling to ") || lower.starts_with("following host to ")
}

/// Returns `true` for Sandbox, Moderator, or Summon HUD toasts that should coalesce/supersede
/// older queued Sandbox/Summon alerts during rapid multi-button bursts.
pub fn is_sandbox_or_summon_toast(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("granted +")
        || lower.contains("unlocked all ")
        || lower.contains("all 66 decorations")
        || lower.contains("all 65 decorations")
        || lower.contains("all 36 outfits")
        || lower.contains("all 21 neighborhoods")
        || lower.contains("free decorating")
        || lower.contains("unlimited lights")
        || lower.contains("walk speed")
        || lower.contains("time of day")
        || lower.contains("zone cheer")
        || lower.contains("summoned everyone")
        || lower.starts_with("summoned to ")
        || lower.contains("moderator")
        || lower.contains("sandbox requires")
}

#[derive(Default)]
pub struct ToastManager {
    queue: VecDeque<(String, ToastKind, f32)>,
    active: Option<ActiveToast>,
    total_shown: u64,
    native_quick_message_calls: u64,
    needs_present: bool,
    root_widget: FWeakObjectPtr,
    panel_slot: FWeakObjectPtr,
    bg_slot: FWeakObjectPtr,
    accent_border: FWeakObjectPtr,
    accent_slot: FWeakObjectPtr,
    label_widget: FWeakObjectPtr,
    label_slot: FWeakObjectPtr,
    last_laid_out_msg: String,
}

impl ToastManager {
    pub fn push(&mut self, message: impl Into<String>, kind: ToastKind) {
        self.push_with_duration(message, kind, DEFAULT_TOAST_SECS);
    }

    /// Immediately displays a toast (used by explicit RPC/action alerts so visual verification
    /// and urgent prompts never sit behind an older 3.5s toast).
    pub fn push_immediate(&mut self, message: impl Into<String>, kind: ToastKind) {
        let msg = sanitize_toast_text(&message.into());
        if msg.is_empty() {
            return;
        }
        self.active = Some(ActiveToast {
            message: msg,
            kind,
            remaining_secs: DEFAULT_TOAST_SECS,
            total_secs: DEFAULT_TOAST_SECS,
        });
        self.total_shown = self.total_shown.saturating_add(1);
        self.needs_present = true;
    }

    /// Removes any queued toasts matching `supersede` and immediately presents `message` as the
    /// active toast (replacing stale active join/leave/vote notifications without FIFO lag).
    pub fn push_superseding<F>(&mut self, message: impl Into<String>, kind: ToastKind, supersede: F)
    where
        F: Fn(&str, ToastKind) -> bool,
    {
        let msg = sanitize_toast_text(&message.into());
        if msg.is_empty() {
            return;
        }
        self.queue.retain(|(m, k, _)| !supersede(m, *k) && m != &msg);
        if self.active.as_ref().is_some_and(|a| a.message == msg && a.kind == kind) {
            if let Some(a) = self.active.as_mut() {
                a.remaining_secs = DEFAULT_TOAST_SECS;
                a.total_secs = DEFAULT_TOAST_SECS;
            }
            return;
        }
        self.active = Some(ActiveToast {
            message: msg,
            kind,
            remaining_secs: DEFAULT_TOAST_SECS,
            total_secs: DEFAULT_TOAST_SECS,
        });
        self.total_shown = self.total_shown.saturating_add(1);
        self.needs_present = true;
    }

    /// Drops any active or queued toasts matching `pred` (e.g. clearing stale Vote toasts on
    /// loading screens or peer session toasts on teardown).
    pub fn clear_matching<F>(&mut self, pred: F)
    where
        F: Fn(&str, ToastKind) -> bool,
    {
        self.queue.retain(|(m, k, _)| !pred(m, *k));
        if self
            .active
            .as_ref()
            .is_some_and(|a| pred(&a.message, a.kind))
        {
            self.active = None;
            self.needs_present = false;
        }
    }

    /// Clears the currently active toast and all queued toasts (e.g. on session exit).
    pub fn clear_all(&mut self) {
        self.active = None;
        self.queue.clear();
        self.needs_present = false;
    }

    pub fn push_with_duration(&mut self, message: impl Into<String>, kind: ToastKind, secs: f32) {
        let msg = sanitize_toast_text(&message.into());
        if msg.is_empty() {
            return;
        }
        let dur = if secs.is_finite() {
            secs.clamp(0.8, 15.0)
        } else {
            DEFAULT_TOAST_SECS
        };
        // Coalesce identical back-to-back toast messages.
        if self.active.as_ref().is_some_and(|a| a.message == msg) {
            if let Some(a) = self.active.as_mut() {
                a.remaining_secs = dur;
                a.total_secs = dur;
            }
            return;
        }
        if self.queue.back().is_some_and(|(m, _, _)| m == &msg) {
            return;
        }
        // Coalesce rapid Sandbox / Summon / Moderator bursts: supersede older queued sandbox
        // alerts (and replace an active sandbox toast directly) so clicking several Sandbox
        // buttons in sequence does not build up a long toast backlog.
        if is_sandbox_or_summon_toast(&msg) {
            self.queue.retain(|(m, _, _)| !is_sandbox_or_summon_toast(m));
            if self
                .active
                .as_ref()
                .is_some_and(|a| is_sandbox_or_summon_toast(&a.message))
            {
                self.active = Some(ActiveToast {
                    message: msg,
                    kind,
                    remaining_secs: dur,
                    total_secs: dur,
                });
                self.total_shown = self.total_shown.saturating_add(1);
                self.needs_present = true;
                return;
            }
            while self.queue.len() >= MAX_SANDBOX_QUEUED_TOASTS {
                self.queue.pop_front();
            }
            self.queue.push_back((msg, kind, dur));
            return;
        }
        if self.queue.len() >= MAX_TOAST_QUEUE {
            self.queue.pop_front();
        }
        self.queue.push_back((msg, kind, dur));
    }

    pub fn tick(&mut self, g: Option<&EngineGlobals>, dt: f32, suppress_for_loading: bool) {
        let dt = crate::sync::sanitize_dt(dt, 0.25);
        if let Some(active) = self.active.as_mut() {
            active.remaining_secs -= dt;
            if active.remaining_secs <= 0.0 {
                self.active = None;
            }
        }
        if !suppress_for_loading && self.active.is_none() {
            if let Some((message, kind, total_secs)) = self.queue.pop_front() {
                self.active = Some(ActiveToast {
                    message,
                    kind,
                    remaining_secs: total_secs,
                    total_secs,
                });
                self.total_shown = self.total_shown.saturating_add(1);
                self.needs_present = true;
            }
        }

        let Some(g) = g else {
            if !suppress_for_loading {
                self.needs_present = false;
            }
            return;
        };

        unsafe {
            self.sync_live_widgets(g, suppress_for_loading);
        }
    }

    unsafe fn teardown_live_widgets(&mut self, g: &EngineGlobals) {
        if let Some(root) = ue_ui::resolve_weak(g, self.root_widget) {
            ue_ui::set_widget_visibility(g, root, slate_visibility::COLLAPSED);
            let _ = ue_ui::remove_from_parent(g, root);
        }
        self.root_widget = FWeakObjectPtr::INVALID;
        self.bg_slot = FWeakObjectPtr::INVALID;
        self.accent_border = FWeakObjectPtr::INVALID;
        self.accent_slot = FWeakObjectPtr::INVALID;
        self.label_widget = FWeakObjectPtr::INVALID;
        self.label_slot = FWeakObjectPtr::INVALID;
        self.last_laid_out_msg.clear();
    }

    unsafe fn sync_live_widgets(&mut self, g: &EngineGlobals, suppress_for_loading: bool) {
        if suppress_for_loading {
            self.teardown_live_widgets(g);
            return;
        }
        let Some(active) = self.active.clone() else {
            self.teardown_live_widgets(g);
            return;
        };

        if self.needs_present {
            self.needs_present = false;
            if let Some(world) = ue_ui::get_live_gworld(g) {
                ue_ui::play_wwise_sfx(g, world, SFX_POP);
                // Prefer invoking LUTT's live `UI_QuickMessage_C` when present in world.
                for qm in ue_ui::find_live_objects_by_class(g, "UI_QuickMessage_C") {
                    if let Some(set_fn) = ue_ui::find_fn_on_obj(g, qm, "SetText") {
                        if let Some(ft) = ue_ui::make_ftext(g, &active.message) {
                            let mut p = ue_ui::DynParams::new();
                            let wrote = p.write_prop(g, set_fn, "In Text", ft)
                                || p.write_prop(g, set_fn, "InText", ft)
                                || p.write_prop(g, set_fn, "Text", ft);
                            if wrote && p.call(g, qm, set_fn).is_ok() {
                                self.native_quick_message_calls =
                                    self.native_quick_message_calls.saturating_add(1);
                                break;
                            }
                        }
                    }
                }
            }
        }

        let display_msg = {
            let formatted = crate::ui::registry::format_slate_display_text(&active.message);
            if formatted.is_empty() {
                active.message.clone()
            } else {
                formatted
            }
        };
        let layout = compute_toast_pill_layout(&display_msg);

        // Always maintain a crisp dynamically-sized Night-Sky midnight-glass toast pill at top-center (Z=140)
        // so toasts are visible on both Title Screen, Pause Menu, and In-World HUD without overflow.
        if ue_ui::resolve_weak(g, self.root_widget).is_none() {
            if let Some(world) = ue_ui::get_live_gworld(g) {
                if let Some(pc) = ue_ui::get_primary_player_controller(g, world) {
                    let cls = ue_ui::find_or_load_class(g, "/Script/UMG.UserWidget");
                    if let Some(root) = ue_ui::create_user_widget(g, world, cls, pc) {
                        if let Some(wt) = ue_ui::ensure_widget_tree(g, root) {
                            if let Some(canvas) =
                                ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.CanvasPanel")
                            {
                                let _ = ue_ui::write_obj_prop(g, wt, "RootWidget", canvas);
                                ue_ui::set_widget_visibility(
                                    g,
                                    canvas,
                                    slate_visibility::HIT_TEST_INVISIBLE,
                                );

                                // Child wrapper CanvasPanel anchored Top-Center `(0.5, 0.0)` with
                                // alignment `(0.5, 0.0)` and pos `(0.0, 24.0)` so the toast stays
                                // dead-center on 16:9, 16:10, 21:9, and 32:9 viewports.
                                let local_accent_x = layout.accent_x - layout.bg_x;
                                let local_accent_y = layout.accent_y - layout.bg_y;
                                let local_label_x = layout.label_x - layout.bg_x;
                                let local_label_y = layout.label_y - layout.bg_y;
                                let toast_parent = ue_ui::construct_widget_in_tree(
                                    g,
                                    wt,
                                    "/Script/UMG.CanvasPanel",
                                )
                                .and_then(|panel| {
                                    ue_ui::set_widget_visibility(
                                        g,
                                        panel,
                                        slate_visibility::HIT_TEST_INVISIBLE,
                                    );
                                    let pslot = ue_ui::add_child_to_canvas(
                                        g,
                                        canvas,
                                        panel,
                                        0.0,
                                        layout.bg_y,
                                        layout.bg_w,
                                        layout.bg_h,
                                    )?;
                                    let _ = ue_ui::set_canvas_slot_anchors_offsets(
                                        g,
                                        pslot,
                                        0.5,
                                        0.0,
                                        0.5,
                                        0.0,
                                        0.0,
                                        layout.bg_y as f32,
                                        layout.bg_w as f32,
                                        layout.bg_h as f32,
                                    );
                                    let _ = ue_ui::set_canvas_slot_alignment(g, pslot, 0.5, 0.0);
                                    self.panel_slot = ue_ui::make_weak(g, pslot);
                                    Some(panel)
                                })
                                .unwrap_or(canvas);
                                let use_local = toast_parent != canvas;
                                let (bg_x, bg_y, acc_x, acc_y, lbl_x, lbl_y) = if use_local {
                                    (0.0, 0.0, local_accent_x, local_accent_y, local_label_x, local_label_y)
                                } else {
                                    (
                                        layout.bg_x,
                                        layout.bg_y,
                                        layout.accent_x,
                                        layout.accent_y,
                                        layout.label_x,
                                        layout.label_y,
                                    )
                                };

                                if let Some(bg) =
                                    ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border")
                                {
                                    ue_ui::set_border_material(g, bg, PATH_MAT_BORDER_TEXTBG);
                                    ue_ui::set_border_color(g, bg, COLOR_TWILIGHT_CARD);
                                    ue_ui::set_widget_visibility(
                                        g,
                                        bg,
                                        slate_visibility::HIT_TEST_INVISIBLE,
                                    );
                                    if let Some(slot) = ue_ui::add_child_to_canvas(
                                        g,
                                        toast_parent,
                                        bg,
                                        bg_x,
                                        bg_y,
                                        layout.bg_w,
                                        layout.bg_h,
                                    ) {
                                        self.bg_slot = ue_ui::make_weak(g, slot);
                                    }
                                }
                                if let Some(accent) =
                                    ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border")
                                {
                                    ue_ui::set_border_color(g, accent, active.kind.accent_color());
                                    ue_ui::set_widget_visibility(
                                        g,
                                        accent,
                                        slate_visibility::HIT_TEST_INVISIBLE,
                                    );
                                    if let Some(slot) = ue_ui::add_child_to_canvas(
                                        g,
                                        toast_parent,
                                        accent,
                                        acc_x,
                                        acc_y,
                                        layout.accent_w,
                                        layout.accent_h,
                                    ) {
                                        self.accent_slot = ue_ui::make_weak(g, slot);
                                    }
                                    self.accent_border = ue_ui::make_weak(g, accent);
                                }
                                if let Some(tb) = ue_ui::construct_widget_in_tree(
                                    g,
                                    wt,
                                    "/Script/UMG.TextBlock",
                                ) {
                                    ue_ui::style_text_block(
                                        g,
                                        tb,
                                        &display_msg,
                                        COLOR_TEXT_STARLIGHT,
                                        16.0,
                                        true,
                                        text_justify::CENTER,
                                        true,
                                    );
                                    ue_ui::set_widget_visibility(
                                        g,
                                        tb,
                                        slate_visibility::HIT_TEST_INVISIBLE,
                                    );
                                    if let Some(slot) = ue_ui::add_child_to_canvas(
                                        g,
                                        toast_parent,
                                        tb,
                                        lbl_x,
                                        lbl_y,
                                        layout.label_w,
                                        layout.label_h,
                                    ) {
                                        self.label_slot = ue_ui::make_weak(g, slot);
                                    }
                                    self.label_widget = ue_ui::make_weak(g, tb);
                                }
                                let _ = ue_ui::add_to_viewport(g, root, 140);
                                self.root_widget = ue_ui::make_weak(g, root);
                                self.last_laid_out_msg = active.message.clone();
                            }
                        }
                    }
                }
            }
        }

        let msg_changed = self.last_laid_out_msg != active.message;
        if msg_changed {
            self.last_laid_out_msg = active.message.clone();
            let has_panel = if let Some(ps) = ue_ui::resolve_weak(g, self.panel_slot) {
                ue_ui::set_canvas_slot_pos_size(g, ps, 0.0, layout.bg_y, layout.bg_w, layout.bg_h);
                true
            } else {
                false
            };
            let (bg_x, bg_y, acc_x, acc_y, lbl_x, lbl_y) = if has_panel {
                (
                    0.0,
                    0.0,
                    layout.accent_x - layout.bg_x,
                    layout.accent_y - layout.bg_y,
                    layout.label_x - layout.bg_x,
                    layout.label_y - layout.bg_y,
                )
            } else {
                (
                    layout.bg_x,
                    layout.bg_y,
                    layout.accent_x,
                    layout.accent_y,
                    layout.label_x,
                    layout.label_y,
                )
            };
            if let Some(s) = ue_ui::resolve_weak(g, self.bg_slot) {
                ue_ui::set_canvas_slot_pos_size(g, s, bg_x, bg_y, layout.bg_w, layout.bg_h);
            }
            if let Some(s) = ue_ui::resolve_weak(g, self.accent_slot) {
                ue_ui::set_canvas_slot_pos_size(
                    g,
                    s,
                    acc_x,
                    acc_y,
                    layout.accent_w,
                    layout.accent_h,
                );
            }
            if let Some(s) = ue_ui::resolve_weak(g, self.label_slot) {
                ue_ui::set_canvas_slot_pos_size(
                    g,
                    s,
                    lbl_x,
                    lbl_y,
                    layout.label_w,
                    layout.label_h,
                );
            }
        }

        if let Some(root) = ue_ui::resolve_weak(g, self.root_widget) {
            let fade = if active.remaining_secs < 0.60 {
                (active.remaining_secs / 0.60).clamp(0.0, 1.0)
            } else {
                1.0
            };
            ue_ui::set_widget_render_opacity(g, root, fade);
        }
        if let Some(accent) = ue_ui::resolve_weak(g, self.accent_border) {
            ue_ui::set_border_color(g, accent, active.kind.accent_color());
        }
        if let Some(lbl) = ue_ui::resolve_weak(g, self.label_widget) {
            if msg_changed {
                ue_ui::set_text_font_for_text(g, lbl, &display_msg, 16.0, true);
            }
            let _ = ue_ui::set_text_block(g, lbl, &display_msg);
        }
    }

    pub fn shutdown(&mut self, g: Option<&EngineGlobals>) {
        if let Some(g) = g {
            unsafe {
                if let Some(root) = ue_ui::resolve_weak(g, self.root_widget) {
                    let _ = ue_ui::remove_from_parent(g, root);
                }
            }
        }
        self.active = None;
        self.queue.clear();
        self.root_widget = FWeakObjectPtr::INVALID;
        self.panel_slot = FWeakObjectPtr::INVALID;
        self.bg_slot = FWeakObjectPtr::INVALID;
        self.accent_border = FWeakObjectPtr::INVALID;
        self.accent_slot = FWeakObjectPtr::INVALID;
        self.label_widget = FWeakObjectPtr::INVALID;
        self.label_slot = FWeakObjectPtr::INVALID;
        self.last_laid_out_msg.clear();
    }

    pub fn snapshot(&self, g: Option<&EngineGlobals>) -> ToastsSnapshot {
        let mounted = g
            .and_then(|gg| unsafe { ue_ui::resolve_weak(gg, self.root_widget) })
            .is_some();
        ToastsSnapshot {
            active: self.active.clone(),
            queued_count: self.queue.len(),
            total_shown: self.total_shown,
            native_quick_message_calls: self.native_quick_message_calls,
            fallback_pill_mounted: mounted,
        }
    }
}

// ---------------------------------------------------------------------------
// Pooled 2..8-Player World-Projected HUD Nametags (`UI_PlayerHUD_C`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct NametagEntry {
    pub peer_id: PeerId,
    pub display_name: String,
    pub zone: String,
    pub world_pos: [f32; 3],
    pub is_host: bool,
    pub screen_override: Option<[f32; 2]>,
    pub projected_screen: Option<[f32; 2]>,
    pub visible: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct NametagsSnapshot {
    pub enabled: bool,
    pub hidden_by_cutscene: bool,
    pub hidden_by_photo_mode: bool,
    pub hidden_by_loading: bool,
    pub hidden_by_pause: bool,
    pub mounted_host: &'static str,
    pub pool_size: usize,
    pub visible_count: usize,
    pub entries: Vec<NametagEntry>,
}

struct NametagSlotWidgets {
    border: FWeakObjectPtr,
    border_slot: FWeakObjectPtr,
    label: FWeakObjectPtr,
    label_slot: FWeakObjectPtr,
    last_unicode_font: Option<bool>,
}

pub struct NametagHudManager {
    entries: Vec<NametagEntry>,
    overlay_root: FWeakObjectPtr,
    mounted_host: &'static str,
    pool: Vec<NametagSlotWidgets>,
    last_recorded_viewport: Option<(f32, f32, f32)>,
}

impl Default for NametagHudManager {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            overlay_root: FWeakObjectPtr::INVALID,
            mounted_host: "none",
            pool: Vec::new(),
            last_recorded_viewport: None,
        }
    }
}

/// Pure policy guard: nametags are hidden when disabled in settings OR during cutscenes,
/// Photo Mode, loading screens / black level-transition fades, or Pause / UI modals.
pub const fn should_display_nametags(
    config_enabled: bool,
    cutscene_active: bool,
    photo_mode_active: bool,
    loading_active: bool,
    pause_or_modal_active: bool,
) -> bool {
    config_enabled
        && !cutscene_active
        && !photo_mode_active
        && !loading_active
        && !pause_or_modal_active
}

impl NametagHudManager {
    pub fn set_entries(&mut self, mut entries: Vec<NametagEntry>) {
        entries.truncate(MAX_NAMETAG_SLOTS);
        self.entries = entries;
    }

    pub fn upsert_entry(&mut self, entry: NametagEntry) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.peer_id == entry.peer_id) {
            *existing = entry;
        } else if self.entries.len() < MAX_NAMETAG_SLOTS {
            self.entries.push(entry);
        }
    }

    pub fn remove_peer(&mut self, peer_id: PeerId) {
        self.entries.retain(|e| e.peer_id != peer_id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn tick(
        &mut self,
        g: Option<&EngineGlobals>,
        config_enabled: bool,
        cutscene_active: bool,
        photo_mode_active: bool,
        loading_active: bool,
        pause_or_modal_active: bool,
    ) {
        let allow_show = should_display_nametags(
            config_enabled,
            cutscene_active,
            photo_mode_active,
            loading_active,
            pause_or_modal_active,
        );
        if !allow_show || self.entries.is_empty() {
            for e in &mut self.entries {
                e.visible = false;
            }
            if let Some(g) = g {
                unsafe { self.hide_all_slots(g) };
            }
            return;
        }

        let Some(g) = g else {
            for e in &mut self.entries {
                e.projected_screen = e.screen_override;
                e.visible = e.projected_screen.is_some();
            }
            return;
        };

        unsafe {
            self.ensure_pool_mounted(g);
            let world = ue_ui::get_live_gworld(g);
            let pc = world.and_then(|w| ue_ui::get_primary_player_controller(g, w));
            let dpi_scale = world.map(|w| ue_ui::get_viewport_scale(g, w)).unwrap_or(1.0);
            let phys_size = pc.and_then(|p| ue_ui::get_viewport_size(g, p));
            if let Some([pw, ph]) = phys_size {
                if self.last_recorded_viewport != Some((pw, ph, dpi_scale)) {
                    self.last_recorded_viewport = Some((pw, ph, dpi_scale));
                    crate::ui::registry::record_viewport_metrics(pw, ph, dpi_scale);
                }
            }
            let [logical_w, logical_h] = phys_size
                .map(|[pw, ph]| physical_to_umg_canvas([pw, ph], dpi_scale))
                .unwrap_or([1920.0, 1080.0]);
            let canvas_w = (logical_w as f64).clamp(640.0, 3840.0);
            let canvas_h = (logical_h as f64).clamp(360.0, 2160.0);

            let slot_count = self.pool.len().min(MAX_NAMETAG_SLOTS);
            struct VisibleNametagLayout {
                slot_idx: usize,
                badge_text: String,
                border_col: FLinearColor,
                text_col: FLinearColor,
            }
            let mut visible_layouts: Vec<VisibleNametagLayout> = Vec::with_capacity(slot_count);
            let mut visible_rects: Vec<NametagRect> = Vec::with_capacity(slot_count);
            let mut slot_visible = [false; MAX_NAMETAG_SLOTS];

            for idx in 0..slot_count {
                let Some(entry) = self.entries.get_mut(idx) else {
                    continue;
                };

                // `entry.world_pos` ALREADY includes the single verified head Z offset from
                // `proxies::HEAD_NAMETAG_Z_OFFSET_CM`; project directly and convert physical
                // viewport pixels -> logical UMG canvas coordinates via `GetViewportScale`.
                let screen = entry.screen_override.or_else(|| {
                    pc.and_then(|p| ue_ui::project_world_to_screen(g, p, entry.world_pos))
                        .map(|phys| physical_to_umg_canvas(phys, dpi_scale))
                });
                entry.projected_screen = screen;

                if let Some([sx, sy]) = screen {
                    let finite_coords = sx.is_finite()
                        && sy.is_finite()
                        && logical_w.is_finite()
                        && logical_h.is_finite();
                    let on_screen = finite_coords
                        && (0.0..=logical_w).contains(&sx)
                        && (0.0..=logical_h).contains(&sy);
                    entry.visible = on_screen;
                    if on_screen {
                        let slate_name =
                            crate::ui::registry::format_slate_display_text(&entry.display_name);
                        let (badge_text, badge_w) =
                            compute_nametag_badge_layout(&slate_name, entry.is_host);
                        let badge_h = NAMETAG_HEIGHT;
                        let bx = (sx as f64 - badge_w * 0.5).clamp(
                            NAMETAG_EDGE_MARGIN,
                            (canvas_w - badge_w - NAMETAG_EDGE_MARGIN).max(NAMETAG_EDGE_MARGIN),
                        );
                        let by = (sy as f64 - badge_h).clamp(
                            NAMETAG_EDGE_MARGIN,
                            (canvas_h - badge_h - NAMETAG_EDGE_MARGIN).max(NAMETAG_EDGE_MARGIN),
                        );
                        let border_col = if entry.is_host {
                            color_amber(0.86)
                        } else {
                            COLOR_TWILIGHT_CARD
                        };
                        let text_col = if entry.is_host {
                            COLOR_TEXT_ESPRESSO
                        } else {
                            COLOR_TEXT_STARLIGHT
                        };
                        slot_visible[idx] = true;
                        visible_layouts.push(VisibleNametagLayout {
                            slot_idx: idx,
                            badge_text,
                            border_col,
                            text_col,
                        });
                        visible_rects.push(NametagRect {
                            x: bx,
                            y: by,
                            w: badge_w,
                            h: badge_h,
                        });
                    }
                } else {
                    entry.visible = false;
                }
            }

            // De-collide overlapping 2D projected nametag pills so 4P-8P clusters never occlude
            // or truncate adjacent labels.
            resolve_nametag_overlaps(&mut visible_rects, canvas_w, canvas_h);

            for (layout, rect) in visible_layouts.iter().zip(visible_rects.iter()) {
                let slot_w = &mut self.pool[layout.slot_idx];
                if let Some(b) = ue_ui::resolve_weak(g, slot_w.border) {
                    ue_ui::set_border_color(g, b, layout.border_col);
                    ue_ui::set_widget_visibility(g, b, slate_visibility::HIT_TEST_INVISIBLE);
                }
                if let Some(bs) = ue_ui::resolve_weak(g, slot_w.border_slot) {
                    ue_ui::set_canvas_slot_pos_size(g, bs, rect.x, rect.y, rect.w, rect.h);
                }
                if let Some(l) = ue_ui::resolve_weak(g, slot_w.label) {
                    let need_unicode =
                        crate::ui::registry::text_needs_unicode_font(&layout.badge_text);
                    if slot_w.last_unicode_font != Some(need_unicode) {
                        ue_ui::set_text_font_for_text(g, l, &layout.badge_text, 13.5, true);
                        slot_w.last_unicode_font = Some(need_unicode);
                    }
                    let _ = ue_ui::set_text_block(g, l, &layout.badge_text);
                    ue_ui::set_text_color(g, l, layout.text_col);
                    ue_ui::set_widget_visibility(g, l, slate_visibility::HIT_TEST_INVISIBLE);
                }
                if let Some(ls) = ue_ui::resolve_weak(g, slot_w.label_slot) {
                    ue_ui::set_canvas_slot_pos_size(
                        g,
                        ls,
                        rect.x + 6.0,
                        rect.y + 4.0,
                        rect.w - 12.0,
                        rect.h - 8.0,
                    );
                }
            }

            for idx in 0..slot_count {
                if !slot_visible[idx] {
                    let slot_w = &self.pool[idx];
                    if let Some(b) = ue_ui::resolve_weak(g, slot_w.border) {
                        ue_ui::set_widget_visibility(g, b, slate_visibility::COLLAPSED);
                    }
                    if let Some(l) = ue_ui::resolve_weak(g, slot_w.label) {
                        ue_ui::set_widget_visibility(g, l, slate_visibility::COLLAPSED);
                    }
                }
            }
        }
    }

    unsafe fn hide_all_slots(&self, g: &EngineGlobals) {
        for slot_w in &self.pool {
            if let Some(b) = ue_ui::resolve_weak(g, slot_w.border) {
                ue_ui::set_widget_visibility(g, b, slate_visibility::COLLAPSED);
            }
            if let Some(l) = ue_ui::resolve_weak(g, slot_w.label) {
                ue_ui::set_widget_visibility(g, l, slate_visibility::COLLAPSED);
            }
        }
    }

    unsafe fn ensure_pool_mounted(&mut self, g: &EngineGlobals) {
        if ue_ui::resolve_weak(g, self.overlay_root).is_some() && self.pool.len() == MAX_NAMETAG_SLOTS
        {
            return;
        }
        let Some(world) = ue_ui::get_live_gworld(g) else { return };
        let Some(pc) = ue_ui::get_primary_player_controller(g, world) else { return };

        let cls = ue_ui::find_or_load_class(g, "/Script/UMG.UserWidget");
        let Some(root) = ue_ui::create_user_widget(g, world, cls, pc) else { return };
        let Some(wt) = ue_ui::ensure_widget_tree(g, root) else { return };
        let Some(canvas) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.CanvasPanel") else {
            return;
        };
        let _ = ue_ui::write_obj_prop(g, wt, "RootWidget", canvas);
        ue_ui::set_widget_visibility(g, canvas, slate_visibility::HIT_TEST_INVISIBLE);

        self.pool.clear();
        for _ in 0..MAX_NAMETAG_SLOTS {
            let Some(border) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.Border") else {
                break;
            };
            ue_ui::set_border_material(g, border, PATH_MAT_BORDER_MAPNAME);
            ue_ui::set_border_color(g, border, COLOR_TWILIGHT_CARD);
            ue_ui::set_widget_visibility(g, border, slate_visibility::COLLAPSED);
            let Some(bslot) = ue_ui::add_child_to_canvas(g, canvas, border, 0.0, 0.0, 196.0, 32.0)
            else {
                break;
            };

            let Some(label) = ue_ui::construct_widget_in_tree(g, wt, "/Script/UMG.TextBlock")
            else {
                break;
            };
            ue_ui::style_text_block(
                g,
                label,
                "",
                COLOR_TEXT_STARLIGHT,
                13.5,
                true,
                text_justify::CENTER,
                false,
            );
            ue_ui::set_widget_visibility(g, label, slate_visibility::COLLAPSED);
            let Some(lslot) = ue_ui::add_child_to_canvas(g, canvas, label, 6.0, 4.0, 184.0, 24.0)
            else {
                break;
            };

            self.pool.push(NametagSlotWidgets {
                border: ue_ui::make_weak(g, border),
                border_slot: ue_ui::make_weak(g, bslot),
                label: ue_ui::make_weak(g, label),
                label_slot: ue_ui::make_weak(g, lslot),
                last_unicode_font: Some(false),
            });
        }

        // Attach cleanly to live `UI_PlayerHUD_C` canvas if present, else low-Z viewport overlay.
        let mut attached_hud = false;
        for hud in ue_ui::find_live_objects_by_class(g, "UI_PlayerHUD_C") {
            if let Some(hud_wt) = ue_ui::read_obj_prop(g, hud, "WidgetTree") {
                if let Some(hud_root) = ue_ui::read_obj_prop(g, hud_wt, "RootWidget") {
                    if let Some(slot) =
                        ue_ui::add_child_to_canvas(g, hud_root, root, 0.0, 0.0, 1920.0, 1080.0)
                    {
                        let _ = ue_ui::set_canvas_slot_full_stretch(g, slot);
                        attached_hud = true;
                        self.mounted_host = "UI_PlayerHUD_C";
                        break;
                    }
                }
            }
        }
        if !attached_hud {
            let _ = ue_ui::add_to_viewport(g, root, 45);
            self.mounted_host = "UUserWidget::AddToViewport(45)";
        }
        self.overlay_root = ue_ui::make_weak(g, root);
        let _ = COLOR_DIVIDER; // keep theme token reference intact
    }

    pub fn shutdown(&mut self, g: Option<&EngineGlobals>) {
        if let Some(g) = g {
            unsafe {
                if let Some(root) = ue_ui::resolve_weak(g, self.overlay_root) {
                    let _ = ue_ui::remove_from_parent(g, root);
                }
            }
        }
        self.overlay_root = FWeakObjectPtr::INVALID;
        self.mounted_host = "none";
        self.pool.clear();
        self.entries.clear();
    }

    pub fn snapshot(
        &self,
        config_enabled: bool,
        cutscene_active: bool,
        photo_mode_active: bool,
        loading_active: bool,
        pause_or_modal_active: bool,
    ) -> NametagsSnapshot {
        NametagsSnapshot {
            enabled: config_enabled,
            hidden_by_cutscene: cutscene_active,
            hidden_by_photo_mode: photo_mode_active,
            hidden_by_loading: loading_active,
            hidden_by_pause: pause_or_modal_active,
            mounted_host: self.mounted_host,
            pool_size: self.pool.len(),
            visible_count: self.entries.iter().filter(|e| e.visible).count(),
            entries: self.entries.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_pill_layout_expands_and_centers_without_overflow() {
        let short = compute_toast_pill_layout("Skip Vote: 1 / 2");
        assert!(short.bg_w >= 380.0 && short.bg_w <= 640.0);
        assert_eq!(short.bg_h, 52.0);
        assert!((short.bg_x + short.bg_w * 0.5 - 960.0).abs() < 1e-6);

        let long = compute_toast_pill_layout(
            "Purchase denied: Motorcycle Helmet — not enough coins in the shared co-op wallet",
        );
        assert!(long.bg_w > 640.0 && long.bg_w <= 1140.0);
        assert!((long.bg_x + long.bg_w * 0.5 - 960.0).abs() < 1e-6);
        assert!(long.label_w < long.bg_w);

        let very_long = compute_toast_pill_layout(&"A".repeat(140));
        assert_eq!(very_long.bg_w, 1140.0);
        assert_eq!(very_long.bg_h, 76.0);
    }

    #[test]
    fn physical_to_umg_canvas_scales_720p_pixels_to_1080p_canvas() {
        let center_720p = physical_to_umg_canvas([640.0, 360.0], 720.0 / 1080.0);
        assert!((center_720p[0] - 960.0).abs() < 0.05);
        assert!((center_720p[1] - 540.0).abs() < 0.05);
    }

    #[test]
    fn superseding_peer_toasts_replace_stale_disconnect_and_clear_on_exit() {
        let mut tm = ToastManager::default();
        tm.push_superseding(
            "GuestSoak left (Session closed)",
            ToastKind::Info,
            |m, _| is_peer_session_toast(m),
        );
        assert_eq!(
            tm.snapshot(None).active.as_ref().unwrap().message,
            "GuestSoak left (Session closed)"
        );

        // Reconnect immediately supersedes stale disconnect toast instead of queuing behind 3.5s.
        tm.push_superseding(
            "GuestSoak joined the town!",
            ToastKind::Success,
            |m, k| is_peer_session_toast(m) || k == ToastKind::Vote,
        );
        let snap = tm.snapshot(None);
        assert_eq!(snap.active.as_ref().unwrap().message, "GuestSoak joined the town!");
        assert_eq!(snap.queued_count, 0);

        // Guest join-host toast ("Joined HostSoak's town!") is also recognized as a peer session toast.
        assert!(is_peer_session_toast("Joined HostSoak's town!"));
        tm.push_superseding(
            "Joined HostSoak's town!",
            ToastKind::Success,
            |m, k| is_peer_session_toast(m) || k == ToastKind::Vote,
        );
        assert_eq!(
            tm.snapshot(None).active.as_ref().unwrap().message,
            "Joined HostSoak's town!"
        );
        tm.clear_matching(|m, _| is_peer_session_toast(m));
        assert!(tm.snapshot(None).active.is_none());

        // Loading-screen vote clear drops Vote toasts without touching unrelated toasts.
        tm.push_superseding("Skip Vote: 1 / 2", ToastKind::Vote, |_, k| k == ToastKind::Vote);
        tm.clear_matching(|_, k| k == ToastKind::Vote);
        assert!(tm.snapshot(None).active.is_none());

        // Zone-settle travel toast clear drops stale in-flight travel toasts without touching other toasts.
        assert!(is_travel_progress_toast("Traveling to Yellowwood Dr..."));
        assert!(is_travel_progress_toast("Following Host to Downtown..."));
        assert!(!is_travel_progress_toast("GuestSoak joined the town!"));
        tm.push("Traveling to Yellowwood Dr...", ToastKind::Info);
        tm.push("Following Host to Downtown...", ToastKind::Info);
        tm.push("World saved!", ToastKind::Success);
        tm.clear_matching(|m, _| is_travel_progress_toast(m));
        tm.tick(None, 0.1, false);
        assert_eq!(
            tm.snapshot(None).active.as_ref().map(|a| a.message.as_str()),
            Some("World saved!")
        );
        assert_eq!(tm.snapshot(None).queued_count, 0);

        // clear_all wipes active + queued session toasts on session exit.
        tm.push_immediate("HostSoak joined the town!", ToastKind::Success);
        tm.push("World saved!", ToastKind::Info);
        tm.clear_all();
        assert!(tm.snapshot(None).active.is_none());
        assert_eq!(tm.snapshot(None).queued_count, 0);

        // Nametags strictly suppressed on loading screens and Pause / modal menus.
        assert!(should_display_nametags(true, false, false, false, false));
        assert!(!should_display_nametags(true, false, false, true, false));
        assert!(!should_display_nametags(true, false, false, false, true));
    }

    #[test]
    fn pause_menu_open_hides_all_nametags_and_closing_restores_them() {
        let mut mgr = NametagHudManager::default();
        mgr.set_entries(vec![
            NametagEntry {
                peer_id: 1,
                display_name: "Host".to_string(),
                zone: "Suburb01".to_string(),
                world_pos: [0.0, 0.0, 200.0],
                is_host: true,
                screen_override: Some([640.0, 320.0]),
                projected_screen: None,
                visible: false,
            },
            NametagEntry {
                peer_id: 2,
                display_name: "Clara".to_string(),
                zone: "Suburb01".to_string(),
                world_pos: [120.0, 0.0, 200.0],
                is_host: false,
                screen_override: Some([980.0, 340.0]),
                projected_screen: None,
                visible: false,
            },
        ]);

        // Normal gameplay -> both nametags visible.
        mgr.tick(None, true, false, false, false, false);
        let open_world = mgr.snapshot(true, false, false, false, false);
        assert_eq!(open_world.visible_count, 2);
        assert!(!open_world.hidden_by_pause);

        // Pause menu opens -> all nametags hidden immediately.
        mgr.tick(None, true, false, false, false, true);
        let paused = mgr.snapshot(true, false, false, false, true);
        assert_eq!(paused.visible_count, 0);
        assert!(paused.hidden_by_pause);
        assert!(paused.entries.iter().all(|e| !e.visible));

        // Pause menu closes -> all nametags restored immediately.
        mgr.tick(None, true, false, false, false, false);
        let resumed = mgr.snapshot(true, false, false, false, false);
        assert_eq!(resumed.visible_count, 2);
        assert!(!resumed.hidden_by_pause);
        assert!(resumed.entries.iter().all(|e| e.visible));
    }

    #[test]
    fn t7_ui_sanitize_display_name_zwj_cjk_rtl_255_char_and_badge_width_cap() {
        // 1. Bidi overrides, isolates, directional marks, and control characters stripped cleanly.
        let rtl_spoof = "\u{202E}\u{2067}Alex\u{2069}\u{202C}\u{200E}\u{200F}\u{061C}\x00\x07\x1B\nEvil";
        assert_eq!(sanitize_display_name(rtl_spoof, MAX_NAMETAG_NAME_CHARS), "Alex Evil");
        assert_eq!(sanitize_display_name(rtl_spoof, MAX_TOAST_NAME_CHARS), "Alex Evil");

        // All-bidi / all-control string becomes empty (and badge layout falls back cleanly).
        assert_eq!(
            sanitize_display_name("\u{202E}\u{2066}\u{2067}\u{2068}\u{2069}\x00\r\n\t", 24),
            ""
        );
        let (fallback_host, w_host) = compute_nametag_badge_layout("\u{202E}\x00", true);
        assert_eq!(fallback_host, "[HOST] Host");
        assert!((NAMETAG_MIN_WIDTH..=NAMETAG_MAX_WIDTH).contains(&w_host));

        // 2. ZWJ emoji sequence preserved within budget and truncated safely on char boundaries
        //    without leaving a dangling trailing ZWJ (`U+200D`).
        let zwj = "👨\u{200D}👩\u{200D}👧\u{200D}👦🎄✨";
        assert_eq!(sanitize_display_name(zwj, MAX_NAMETAG_NAME_CHARS), zwj);
        let cut_zwj = sanitize_display_name(zwj, 2);
        assert!(!cut_zwj.ends_with('\u{200D}'));
        assert_eq!(cut_zwj, "👨");

        // 3. CJK preserved intact & badge width strictly clamped to <= 260 px.
        let cjk = "町の灯りクリスマス星";
        assert_eq!(sanitize_display_name(cjk, MAX_NAMETAG_NAME_CHARS), cjk);
        let (cjk_badge, cjk_w) = compute_nametag_badge_layout(cjk, true);
        assert!(cjk_badge.starts_with("[HOST] "));
        assert!(cjk_w >= NAMETAG_MIN_WIDTH && cjk_w <= NAMETAG_MAX_WIDTH);

        // 4. 255-char hostile Steam name truncated on char boundaries (<=24 nametags, <=32 toasts)
        //    and toast/badge widths strictly bounded.
        let long_name = format!("🎄{}", "W".repeat(254));
        let nt_clean = sanitize_display_name(&long_name, MAX_NAMETAG_NAME_CHARS);
        let toast_clean = sanitize_display_name(&long_name, MAX_TOAST_NAME_CHARS);
        assert_eq!(nt_clean.chars().count(), MAX_NAMETAG_NAME_CHARS);
        assert_eq!(toast_clean.chars().count(), MAX_TOAST_NAME_CHARS);
        let (_, long_badge_w) = compute_nametag_badge_layout(&long_name, true);
        assert_eq!(long_badge_w, NAMETAG_MAX_WIDTH);

        let toast_layout = compute_toast_pill_layout(&format!("{long_name} joined the town!"));
        assert!(toast_layout.bg_w >= TOAST_MIN_WIDTH && toast_layout.bg_w <= TOAST_MAX_WIDTH);
        assert!(toast_layout.label_w < toast_layout.bg_w);

        // 5. NaN / Inf dt and duration never poison ToastManager.
        let mut tm = ToastManager::default();
        tm.push_with_duration("Starlight", ToastKind::Info, f32::NAN);
        tm.tick(None, f32::NAN, false);
        tm.tick(None, f32::INFINITY, false);
        tm.tick(None, -1.0, false);
        let active = tm.snapshot(None).active.expect("toast stays active on NaN/Inf dt");
        assert!(active.remaining_secs.is_finite());
        assert!(active.total_secs.is_finite());
    }

    #[test]
    fn top_center_toast_pill_centers_cleanly_on_16_9_16_10_21_9_and_32_9() {
        let layout = compute_toast_pill_layout("CozyHost joined the town!");
        for logical_w in [1728.0_f64, 1920.0, 2580.0, 3840.0] {
            let (x, y, w, h) = toast_pill_rect_in_viewport(layout, logical_w);
            assert!(((x + w * 0.5) - logical_w * 0.5).abs() < 1e-6);
            assert!(x >= 0.0 && x + w <= logical_w);
            assert_eq!(y, 24.0);
            assert_eq!(h, 52.0);
        }

        // 4K (3840x2160 @ DPI 2.0) and 21:9 1440p (3440x1440 @ DPI 1.3333) nametag projection math
        let logical_4k = physical_to_umg_canvas([3840.0, 2160.0], 2.0);
        assert!((logical_4k[0] - 1920.0).abs() < 0.05);
        assert!((logical_4k[1] - 1080.0).abs() < 0.05);
        let logical_uw = physical_to_umg_canvas([3440.0, 1440.0], 1440.0 / 1080.0);
        assert!((logical_uw[0] - 2580.0).abs() < 0.05);
        assert!((logical_uw[1] - 1080.0).abs() < 0.05);
    }

    fn assert_all_nametags_disjoint_and_in_bounds(
        rects: &[NametagRect],
        canvas_w: f64,
        canvas_h: f64,
    ) {
        for (i, r) in rects.iter().enumerate() {
            assert!(r.x.is_finite() && r.y.is_finite(), "rect {i} non-finite: {r:?}");
            let max_x = (canvas_w - r.w - NAMETAG_EDGE_MARGIN).max(NAMETAG_EDGE_MARGIN);
            let max_y = (canvas_h - r.h - NAMETAG_EDGE_MARGIN).max(NAMETAG_EDGE_MARGIN);
            assert!(
                r.x >= NAMETAG_EDGE_MARGIN - 1e-6 && r.x <= max_x + 1e-6,
                "rect {i} x out of bounds: {r:?}"
            );
            assert!(
                r.y >= NAMETAG_EDGE_MARGIN - 1e-6 && r.y <= max_y + 1e-6,
                "rect {i} y out of bounds: {r:?}"
            );
            for (j, o) in rects.iter().enumerate().skip(i + 1) {
                assert!(
                    !nametag_rects_collide(r, o, NAMETAG_OVERLAP_PAD_X, NAMETAG_OVERLAP_PAD_Y),
                    "rects {i} ({r:?}) and {j} ({o:?}) still collide"
                );
            }
        }
    }

    #[test]
    fn resolve_nametag_overlaps_preserves_separated_and_nudges_colliding_upward() {
        // 1. Separated pills stay completely untouched.
        let mut separated = [
            NametagRect { x: 200.0, y: 540.0, w: 140.0, h: NAMETAG_HEIGHT },
            NametagRect { x: 420.0, y: 535.0, w: 140.0, h: NAMETAG_HEIGHT },
            NametagRect { x: 640.0, y: 545.0, w: 140.0, h: NAMETAG_HEIGHT },
        ];
        let before = separated;
        resolve_nametag_overlaps(&mut separated, 1920.0, 1080.0);
        assert_eq!(separated, before);

        // 2. Two overlapping pills (H5 StressBot2 behind StressBot3): foreground stays anchored,
        //    background pill nudges upward by `badge_h + 4.0` with unchanged x.
        let mut h5_pair = [
            NametagRect { x: 670.0, y: 548.0, w: 140.0, h: NAMETAG_HEIGHT }, // back (StressBot2)
            NametagRect { x: 755.0, y: 560.0, w: 140.0, h: NAMETAG_HEIGHT }, // front (StressBot3)
        ];
        resolve_nametag_overlaps(&mut h5_pair, 1920.0, 1080.0);
        assert_eq!(h5_pair[1].y, 560.0);
        assert_eq!(h5_pair[0].x, 670.0);
        assert!((h5_pair[0].y - (560.0 - NAMETAG_HEIGHT - NAMETAG_OVERLAP_PAD_Y)).abs() < 1e-6);
        assert_all_nametags_disjoint_and_in_bounds(&h5_pair, 1920.0, 1080.0);

        // 3. H6 4-pill cluster (StressBot2 + StressBot3 + GuestHost + StressBot4): GuestHost
        //    bridges StressBot3 & StressBot4 while StressBot2 overlaps StressBot3.
        let mut h6_cluster = [
            NametagRect { x: 905.0, y: 545.0, w: 140.0, h: NAMETAG_HEIGHT },  // StressBot2
            NametagRect { x: 985.0, y: 555.0, w: 140.0, h: NAMETAG_HEIGHT },  // StressBot3
            NametagRect { x: 1090.0, y: 548.0, w: 140.0, h: NAMETAG_HEIGHT }, // GuestHost
            NametagRect { x: 1175.0, y: 555.0, w: 140.0, h: NAMETAG_HEIGHT }, // StressBot4
        ];
        resolve_nametag_overlaps(&mut h6_cluster, 1920.0, 1080.0);
        assert_eq!(h6_cluster[1].y, 555.0);
        assert_eq!(h6_cluster[3].y, 555.0);
        assert_all_nametags_disjoint_and_in_bounds(&h6_cluster, 1920.0, 1080.0);
    }

    #[test]
    fn resolve_nametag_overlaps_handles_8p_pileup_top_bottom_edges_and_nan() {
        // 1. 8 identical mid-screen pills stack cleanly upward without overlap.
        let mut mid_8p = [NametagRect { x: 890.0, y: 600.0, w: 160.0, h: NAMETAG_HEIGHT }; 8];
        resolve_nametag_overlaps(&mut mid_8p, 1920.0, 1080.0);
        assert_all_nametags_disjoint_and_in_bounds(&mid_8p, 1920.0, 1080.0);

        // 2. 8 identical pills at the top margin (y = 16.0): upward hits ceiling -> stacks cleanly
        //    downward inside viewport without clipping or colliding.
        let mut top_8p = [NametagRect { x: 890.0, y: 16.0, w: 160.0, h: NAMETAG_HEIGHT }; 8];
        resolve_nametag_overlaps(&mut top_8p, 1920.0, 1080.0);
        assert_all_nametags_disjoint_and_in_bounds(&top_8p, 1920.0, 1080.0);

        // 3. 8 identical pills at the bottom edge on minimum clamped canvas (640x360).
        let mut bot_8p = [NametagRect { x: 240.0, y: 312.0, w: 160.0, h: NAMETAG_HEIGHT }; 8];
        resolve_nametag_overlaps(&mut bot_8p, 640.0, 360.0);
        assert_all_nametags_disjoint_and_in_bounds(&bot_8p, 640.0, 360.0);

        // 4. Non-finite coordinates never panic and resolve cleanly inside safe viewport margins.
        let mut weird = [
            NametagRect { x: f64::NAN, y: f64::INFINITY, w: 140.0, h: NAMETAG_HEIGHT },
            NametagRect { x: -50.0, y: -20.0, w: 140.0, h: NAMETAG_HEIGHT },
        ];
        resolve_nametag_overlaps(&mut weird, 1920.0, 1080.0);
        assert_all_nametags_disjoint_and_in_bounds(&weird, 1920.0, 1080.0);
    }

    #[test]
    fn bug_w2a_04_rapid_sandbox_toasts_coalesce_without_long_backlog() {
        let mut mgr = ToastManager::default();
        // Rapid burst of 7 Sandbox & Summon actions while first one becomes active.
        mgr.push("Host granted +500 Coins!", ToastKind::Success);
        mgr.tick(None, 0.016, false);
        assert_eq!(
            mgr.active.as_ref().map(|a| a.message.as_str()),
            Some("Host granted +500 Coins!")
        );

        for msg in [
            "Host enabled Free Decorating!",
            "Host unlocked all 66 Decorations!",
            "Host unlocked all 36 Outfits!",
            "Host unlocked all 21 Neighborhoods!",
            "Host set Walk Speed to 2.0x!",
            "Host summoned everyone to Midtown!",
        ] {
            mgr.push(msg, ToastKind::Info);
        }
        assert!(
            mgr.queue.len() <= MAX_SANDBOX_QUEUED_TOASTS,
            "rapid sandbox burst must stay bounded (got {})",
            mgr.queue.len()
        );
        assert_eq!(mgr.queue.len(), 0);
        assert_eq!(
            mgr.active.as_ref().map(|a| a.message.as_str()),
            Some("Host summoned everyone to Midtown!")
        );

        // When a non-sandbox toast is active, queued sandbox toasts coalesce to 1 latest entry
        // without clobbering the non-sandbox active toast.
        let mut mgr2 = ToastManager::default();
        mgr2.push("Co-op world saved!", ToastKind::Success);
        mgr2.tick(None, 0.016, false);
        mgr2.push("Host granted +500 Coins!", ToastKind::Success);
        mgr2.push("Host enabled Unlimited Lights!", ToastKind::Info);
        mgr2.push("Host set Walk Speed to 1.5x!", ToastKind::Info);
        assert_eq!(
            mgr2.active.as_ref().map(|a| a.message.as_str()),
            Some("Co-op world saved!")
        );
        assert_eq!(mgr2.queue.len(), 1);
        assert_eq!(mgr2.queue[0].0, "Host set Walk Speed to 1.5x!");
    }

    #[test]
    fn time_of_day_toasts_coalesce_across_rapid_preset_switches() {
        let mut mgr = ToastManager::default();
        mgr.push("Time of Day: Day", ToastKind::Info);
        mgr.tick(None, 0.016, false);
        for msg in [
            "Time of Day: Evening",
            "Time of Day: Night",
            "Time of Day: Snowy",
            "Time of Day: Auto",
        ] {
            mgr.push(msg, ToastKind::Info);
        }
        assert_eq!(mgr.queue.len(), 0);
        assert_eq!(
            mgr.active.as_ref().map(|a| a.message.as_str()),
            Some("Time of Day: Auto")
        );
    }
}
