//! Embedded HiDPI glowing hardware layout diagrams (`2560x1280` KBM, `2048x1024` gamepads),
//! normalized hotspot tables, `256x256` glow masks, and `3840x2160` night-sky modal backdrop.

use crate::diagram_hotspots::{
    KBM_ANSI_HOTSPOTS, PS5_DUALSENSE_HOTSPOTS, SWITCH_PRO_HOTSPOTS, XBOX_SERIES_HOTSPOTS,
};

/// Hardware layout diagram platforms supported by the native Controls Remapper UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiagramPlatform {
    KbmAnsi,
    XboxSeries,
    Ps5DualSense,
    SwitchPro,
}

/// Normalized `[0.0..=1.0]` clickable button/key hitbox & `M_UI_Glow` overlay anchor.
#[derive(Debug, Clone, Copy)]
pub struct HotspotSpec {
    pub ue_key: &'static str,
    pub display_label: &'static str,
    pub x_norm: f32,
    pub y_norm: f32,
    pub w_norm: f32,
    pub h_norm: f32,
    pub is_round: bool,
}

/// Pre-baked lossless RGBA PNG hardware layout diagram paired with its synchronized hotspot table.
pub struct DiagramAsset {
    pub platform: DiagramPlatform,
    pub width: u32,
    pub height: u32,
    pub png_bytes: &'static [u8],
    pub hotspots: &'static [HotspotSpec],
    pub hotspots_json: &'static str,
}

static DIAGRAM_KBM_ANSI: DiagramAsset = DiagramAsset {
    platform: DiagramPlatform::KbmAnsi,
    width: 2560,
    height: 1280,
    png_bytes: include_bytes!("../assets/diagrams/kbm_ansi.png"),
    hotspots: KBM_ANSI_HOTSPOTS,
    hotspots_json: include_str!("../assets/diagrams/kbm_ansi_hotspots.json"),
};

static DIAGRAM_XBOX_SERIES: DiagramAsset = DiagramAsset {
    platform: DiagramPlatform::XboxSeries,
    width: 2048,
    height: 1024,
    png_bytes: include_bytes!("../assets/diagrams/xbox_series.png"),
    hotspots: XBOX_SERIES_HOTSPOTS,
    hotspots_json: include_str!("../assets/diagrams/xbox_series_hotspots.json"),
};

static DIAGRAM_PS5_DUALSENSE: DiagramAsset = DiagramAsset {
    platform: DiagramPlatform::Ps5DualSense,
    width: 2048,
    height: 1024,
    png_bytes: include_bytes!("../assets/diagrams/ps5_dualsense.png"),
    hotspots: PS5_DUALSENSE_HOTSPOTS,
    hotspots_json: include_str!("../assets/diagrams/ps5_dualsense_hotspots.json"),
};

static DIAGRAM_SWITCH_PRO: DiagramAsset = DiagramAsset {
    platform: DiagramPlatform::SwitchPro,
    width: 2048,
    height: 1024,
    png_bytes: include_bytes!("../assets/diagrams/switch_pro.png"),
    hotspots: SWITCH_PRO_HOTSPOTS,
    hotspots_json: include_str!("../assets/diagrams/switch_pro_hotspots.json"),
};

static GLOW_MASK_ROUND: &[u8] = include_bytes!("../assets/glow/glow_round.png");
static GLOW_MASK_RECT: &[u8] = include_bytes!("../assets/glow/glow_rect.png");
static MENU_NIGHT_SKY_BG: &[u8] = include_bytes!("../assets/ui/menu_night_sky_bg.png");

/// Returns the pre-baked HiDPI RGBA PNG diagram (`2560x1280` KBM, `2048x1024` gamepads) and exact hotspot metadata for `platform`.
pub fn diagram(platform: DiagramPlatform) -> &'static DiagramAsset {
    match platform {
        DiagramPlatform::KbmAnsi => &DIAGRAM_KBM_ANSI,
        DiagramPlatform::XboxSeries => &DIAGRAM_XBOX_SERIES,
        DiagramPlatform::Ps5DualSense => &DIAGRAM_PS5_DUALSENSE,
        DiagramPlatform::SwitchPro => &DIAGRAM_SWITCH_PRO,
    }
}

/// Returns a pre-baked `256x256` pure-white soft alpha glow halo PNG (`is_round`: radial vs rounded-rect).
pub fn glow_mask_png(is_round: bool) -> &'static [u8] {
    if is_round {
        GLOW_MASK_ROUND
    } else {
        GLOW_MASK_RECT
    }
}

/// Returns the pre-baked `3840x2160` 4K RGBA8 starry winter night-sky modal backdrop PNG
/// (with 58px AA rounded corners, subtle warm-gold outer hairline, `>=2px` alpha=0 perimeter, and draped Christmas garlands).
pub fn menu_night_sky_bg_png() -> &'static [u8] {
    MENU_NIGHT_SKY_BG
}
