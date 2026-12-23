//! Cozy LUTT action category colors, interactive glow states, and shared palette constants.

/// Semantic action categories displayed in the Controls Remapper & glowing hardware diagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionCategory {
    Movement,
    Decorating,
    CameraView,
    WorldTools,
    MenusUi,
}

/// Interactive capture ("listening") glow color: Amber Gold `#FFB703` (linear RGBA for UE5 `FLinearColor`).
pub const COLOR_LISTEN_AMBER: [f32; 4] = [1.0, 0.473_532, 0.000_911, 1.0];

/// Successful bind confirmation flash color: Cozy Mint `#7CE8B5` (linear RGBA for UE5 `FLinearColor`).
pub const COLOR_SUCCESS_MINT: [f32; 4] = [0.201_556, 0.806_952, 0.462_077, 1.0];

/// Keybind collision pulse color: Warm Coral `#FF595E` (linear RGBA for UE5 `FLinearColor`).
pub const COLOR_CONFLICT_CORAL: [f32; 4] = [1.0, 0.100_481, 0.111_932, 1.0];

impl ActionCategory {
    /// Packed `0xRRGGBBAA` sRGB color constant for this category.
    pub const fn rgba_hex(self) -> u32 {
        match self {
            Self::Movement => 0x6EC6_FFFF,   // Sky Blue   #6EC6FF
            Self::Decorating => 0xFFD1_66FF, // Warm Gold  #FFD166
            Self::CameraView => 0x7CE8_B5FF, // Cozy Mint  #7CE8B5
            Self::WorldTools => 0xFF8C_7AFF, // Warm Coral #FF8C7A
            Self::MenusUi => 0xC9A7_FFFF,    // Soft Lilac #C9A7FF
        }
    }

    /// IEC 61966-2-1 sRGB-to-linear RGBA floats matching Unreal Engine `FLinearColor`.
    pub const fn linear_rgba(self) -> [f32; 4] {
        match self {
            Self::Movement => [0.155_926, 0.564_712, 1.0, 1.0],
            Self::Decorating => [1.0, 0.637_597, 0.132_868, 1.0],
            Self::CameraView => [0.201_556, 0.806_952, 0.462_077, 1.0],
            Self::WorldTools => [1.0, 0.262_251, 0.194_618, 1.0],
            Self::MenusUi => [0.584_078, 0.386_429, 1.0, 1.0],
        }
    }

    /// Human-readable section header label for the Controls Remapper UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Movement => "Movement",
            Self::Decorating => "Decorating",
            Self::CameraView => "Camera & View",
            Self::WorldTools => "World & Tools",
            Self::MenusUi => "Menus & UI",
        }
    }
}
