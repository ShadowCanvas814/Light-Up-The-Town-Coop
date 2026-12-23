//! Pre-baked 256x256 cozy LUTT-palette PNG glyph packs embedded via `include_bytes!`.

/// Logical glyph pack grouping matching LUTT's `ControllerData_PC_*` hydration pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GlyphPack {
    XboxMissing,
    PlayStation,
    Nintendo,
    KeyboardMissing,
}

/// Pre-baked lossless `256x256` RGBA PNG glyph bound to a canonical Unreal Engine 5 `FKey` name.
pub struct GlyphAsset {
    pub ue_key: &'static str,
    pub pack: GlyphPack,
    pub width: u32,
    pub height: u32,
    pub png_bytes: &'static [u8],
}

macro_rules! glyph_entry {
    ($pack:expr, $dir:literal, $key:literal) => {
        GlyphAsset {
            ue_key: $key,
            pack: $pack,
            width: 256,
            height: 256,
            png_bytes: include_bytes!(concat!("../assets/glyphs/", $dir, "/", $key, ".png")),
        }
    };
}

macro_rules! gamepad_pack {
    ($const_name:ident, $pack:expr, $dir:literal) => {
        static $const_name: &[GlyphAsset] = &[
            glyph_entry!($pack, $dir, "Gamepad_FaceButton_Bottom"),
            glyph_entry!($pack, $dir, "Gamepad_FaceButton_Right"),
            glyph_entry!($pack, $dir, "Gamepad_FaceButton_Left"),
            glyph_entry!($pack, $dir, "Gamepad_FaceButton_Top"),
            glyph_entry!($pack, $dir, "Gamepad_LeftShoulder"),
            glyph_entry!($pack, $dir, "Gamepad_RightShoulder"),
            glyph_entry!($pack, $dir, "Gamepad_LeftTrigger"),
            glyph_entry!($pack, $dir, "Gamepad_RightTrigger"),
            glyph_entry!($pack, $dir, "Gamepad_LeftTriggerAxis"),
            glyph_entry!($pack, $dir, "Gamepad_RightTriggerAxis"),
            glyph_entry!($pack, $dir, "Gamepad_Special_Left"),
            glyph_entry!($pack, $dir, "Gamepad_Special_Right"),
            glyph_entry!($pack, $dir, "Gamepad_LeftThumbstick"),
            glyph_entry!($pack, $dir, "Gamepad_RightThumbstick"),
            glyph_entry!($pack, $dir, "Gamepad_Left2D"),
            glyph_entry!($pack, $dir, "Gamepad_Right2D"),
            glyph_entry!($pack, $dir, "Gamepad_LeftX"),
            glyph_entry!($pack, $dir, "Gamepad_LeftY"),
            glyph_entry!($pack, $dir, "Gamepad_RightX"),
            glyph_entry!($pack, $dir, "Gamepad_RightY"),
            glyph_entry!($pack, $dir, "Gamepad_LeftStick_Up"),
            glyph_entry!($pack, $dir, "Gamepad_LeftStick_Down"),
            glyph_entry!($pack, $dir, "Gamepad_LeftStick_Left"),
            glyph_entry!($pack, $dir, "Gamepad_LeftStick_Right"),
            glyph_entry!($pack, $dir, "Gamepad_RightStick_Up"),
            glyph_entry!($pack, $dir, "Gamepad_RightStick_Down"),
            glyph_entry!($pack, $dir, "Gamepad_RightStick_Left"),
            glyph_entry!($pack, $dir, "Gamepad_RightStick_Right"),
            glyph_entry!($pack, $dir, "Gamepad_DPad_Up"),
            glyph_entry!($pack, $dir, "Gamepad_DPad_Down"),
            glyph_entry!($pack, $dir, "Gamepad_DPad_Left"),
            glyph_entry!($pack, $dir, "Gamepad_DPad_Right"),
            glyph_entry!($pack, $dir, "Gamepad_DPad_2D"),
        ];
    };
}

static XBOX_MISSING_GLYPHS: &[GlyphAsset] = &[
    glyph_entry!(GlyphPack::XboxMissing, "xbox_missing", "Gamepad_Special_Right"),
    glyph_entry!(GlyphPack::XboxMissing, "xbox_missing", "Gamepad_LeftTriggerAxis"),
    glyph_entry!(GlyphPack::XboxMissing, "xbox_missing", "Gamepad_RightTriggerAxis"),
];

gamepad_pack!(PLAYSTATION_GLYPHS, GlyphPack::PlayStation, "playstation");
gamepad_pack!(NINTENDO_GLYPHS, GlyphPack::Nintendo, "nintendo");

static KEYBOARD_MISSING_GLYPHS: &[GlyphAsset] = &[
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Zero"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "One"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Two"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Three"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Four"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Five"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Six"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Seven"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Eight"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Nine"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Escape"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Tilde"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "CapsLock"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "BackSpace"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Delete"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Insert"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Home"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "End"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "PageUp"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "PageDown"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "RightShift"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "RightControl"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "RightAlt"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F1"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F2"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F3"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F4"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F5"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F6"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F7"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F8"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F9"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F10"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F11"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "F12"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Up"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Down"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Left"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Right"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "ThumbMouseButton"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "ThumbMouseButton2"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "MouseScrollUp"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "MouseScrollDown"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadZero"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadOne"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadTwo"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadThree"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadFour"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadFive"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadSix"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadSeven"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadEight"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "NumPadNine"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Add"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Subtract"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Multiply"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Divide"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Decimal"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Hyphen"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Equals"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "LeftBracket"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "RightBracket"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Backslash"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Semicolon"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Apostrophe"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Comma"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Period"),
    glyph_entry!(GlyphPack::KeyboardMissing, "keyboard_missing", "Slash"),
];

fn canonical_alias(ue_key: &str) -> &str {
    match ue_key {
        "0" => "Zero",
        "1" => "One",
        "2" => "Two",
        "3" => "Three",
        "4" => "Four",
        "5" => "Five",
        "6" => "Six",
        "7" => "Seven",
        "8" => "Eight",
        "9" => "Nine",
        "Esc" => "Escape",
        "Backspace" => "BackSpace",
        "Minus" => "Hyphen",
        "BackSlash" => "Backslash",
        "NumPad0" => "NumPadZero",
        "NumPad1" => "NumPadOne",
        "NumPad2" => "NumPadTwo",
        "NumPad3" => "NumPadThree",
        "NumPad4" => "NumPadFour",
        "NumPad5" => "NumPadFive",
        "NumPad6" => "NumPadSix",
        "NumPad7" => "NumPadSeven",
        "NumPad8" => "NumPadEight",
        "NumPad9" => "NumPadNine",
        other => other,
    }
}

/// Returns every pre-baked glyph in `pack` with canonical UE5 `FKey` names.
pub fn all_glyphs(pack: GlyphPack) -> &'static [GlyphAsset] {
    match pack {
        GlyphPack::XboxMissing => XBOX_MISSING_GLYPHS,
        GlyphPack::PlayStation => PLAYSTATION_GLYPHS,
        GlyphPack::Nintendo => NINTENDO_GLYPHS,
        GlyphPack::KeyboardMissing => KEYBOARD_MISSING_GLYPHS,
    }
}

/// Looks up the pre-baked `256x256` RGBA PNG bytes for `ue_key` inside `pack`.
pub fn glyph_png(pack: GlyphPack, ue_key: &str) -> Option<&'static [u8]> {
    let slice = all_glyphs(pack);
    if let Some(found) = slice.iter().find(|g| g.ue_key == ue_key) {
        return Some(found.png_bytes);
    }
    let aliased = canonical_alias(ue_key);
    if aliased != ue_key {
        return slice.iter().find(|g| g.ue_key == aliased).map(|g| g.png_bytes);
    }
    None
}
