//! Pure-Rust (zero Win32) protocol, state machines, CRDTs, input conflict solver,
//! and configuration schemas for `LUTT-Coop`.

pub mod config;
pub mod crdt;
pub mod cutscene_vote;
pub mod dec_dag;
pub mod input_conflict;
pub mod messages;
pub mod wire;

use serde::{Deserialize, Serialize};
use std::fmt;

/// Wire protocol version enforced on handshake and Steam lobby filter (`lutt_proto`).
pub const PROTOCOL_VERSION: u16 = 1;

/// Default Steam AppID for *Light Up The Town*.
pub const STEAM_APP_ID: u32 = 3419910;

/// Stable 2..8-player peer identifier assigned by the Host (`0` = Host).
pub type PeerId = u8;

/// Host peer ID is always `0`.
pub const HOST_PEER_ID: PeerId = 0;

/// Maximum coins granted by a single sandbox `CheatAction::GrantCoins` request.
pub const MAX_CHEAT_GRANT_COINS: u32 = 10_000;

/// Minimum synced co-op walk-speed multiplier percentage (`1.0x`).
pub const MIN_MOVE_SPEED_PCT: u16 = 100;

/// Maximum synced co-op walk-speed multiplier percentage (`2.0x`).
pub const MAX_MOVE_SPEED_PCT: u16 = 200;

/// Clamps a sandbox coin-grant request to `0..=MAX_CHEAT_GRANT_COINS`.
#[inline]
pub const fn clamp_cheat_coins(amount: u32) -> u32 {
    if amount == 0 {
        0
    } else if amount > MAX_CHEAT_GRANT_COINS {
        MAX_CHEAT_GRANT_COINS
    } else {
        amount
    }
}

/// Clamps a synced walk-speed percentage to `MIN_MOVE_SPEED_PCT..=MAX_MOVE_SPEED_PCT`.
#[inline]
pub const fn clamp_move_speed_pct(pct: u16) -> u16 {
    if pct < MIN_MOVE_SPEED_PCT {
        MIN_MOVE_SPEED_PCT
    } else if pct > MAX_MOVE_SPEED_PCT {
        MAX_MOVE_SPEED_PCT
    } else {
        pct
    }
}

/// 16-byte UE5 `FGuid` stored in raw little-endian memory order (four `u32` words).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    pub const ZERO: Self = Self([0u8; 16]);

    #[inline]
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    #[inline]
    pub fn is_zero(&self) -> bool {
        self.0 == [0u8; 16]
    }

    pub fn to_hex(&self) -> String {
        let mut s = String::with_capacity(32);
        for b in self.0 {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let clean: String = hex.chars().filter(|c| *c != '-').collect();
        if clean.len() != 32 {
            return None;
        }
        let mut out = [0u8; 16];
        for (i, chunk) in clean.as_bytes().chunks_exact(2).enumerate() {
            let hi = (chunk[0] as char).to_digit(16)? as u8;
            let lo = (chunk[1] as char).to_digit(16)? as u8;
            out[i] = (hi << 4) | lo;
        }
        Some(Self(out))
    }
}

impl fmt::Debug for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Guid({})", self.to_hex())
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Deterministic FNV-1a 32-bit hash for compact zone/location IDs in high-frequency packets.
#[inline]
pub fn hash_location_id(location_id: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in location_id.as_bytes() {
        hash ^= *b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// All 21 verified campaign locations (`LocationId`, `DisplayName`, `SavLevelPrefix`).
pub const CAMPAIGN_LOCATIONS: &[(&str, &str, &str)] = &[
    ("TutHome", "Home", "Tutorial_Home"),
    ("Suburb01", "Yellowwood Dr.", "Suburb01Edit"),
    ("Suburb02", "Sagebrush Ave", "Suburb02"),
    ("Suburb03", "Suburb 03", "Suburb03"),
    ("Suburb04", "Suburb 04", "Suburb04B"),
    ("Suburb05", "Suburb 05", "Suburb05"),
    ("Suburb06", "Meadowlark St.", "Suburb06"),
    ("Midtown", "Mainstreet", "Midtown01"),
    ("Apartment", "Apartments", "Apartment01"),
    ("Public", "Public Buildings", "PublicBuildings01"),
    ("Downtown", "Downtown", "Downtown01B"),
    ("HospitalRadio", "Hospital & Radio", "Hospital_RadioStation"),
    ("LibraryPostOffice", "The Library", "Library"),
    ("Park01", "Bell Park", "Park"),
    ("Park02", "Park 02", "Park02"),
    ("Park03", "The Cottage", "Park03"),
    ("School", "Bellflower Elementary", "School"),
    ("TrainStation", "Train Station", "TrainStation"),
    ("Market", "Market", "Market"),
    ("Market02", "Market 02", "Market02"),
    ("Tower", "Tower", "Tower"),
];

/// Non-map / special streaming levels verified in `DT_LevelLoadConfigs`.
pub const NON_MAP_LOCATIONS: &[&str] = &[
    "Home_Int_MENU",
    "Windmill01",
    "HedgeMaze",
    "MarketPOSTGAME",
    "Credits",
];

/// Returns true if `location_id` is a known LUTT streaming location.
pub fn is_known_location(location_id: &str) -> bool {
    CAMPAIGN_LOCATIONS.iter().any(|(id, _, _)| *id == location_id)
        || NON_MAP_LOCATIONS.contains(&location_id)
}

fn has_forbidden_path_chars(path: &str) -> bool {
    path.is_empty()
        || path.contains("..")
        || path.contains('\\')
        || path.chars().any(char::is_control)
}

/// All 66 verified shipping decoration style (`DS_*`) asset paths.
pub const ALL_DECORATION_STYLES: &[&str] = &[
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_Garland.DS_Cable_Garland",
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_Tinsel.DS_Cable_Tinsel",
    "/Game/Blueprints/DecorationData/Cables/DS_Cable_TinselGold.DS_Cable_TinselGold",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_BigBulb.DS_StringLight_BigBulb",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Blue.DS_StringLight_Blue",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_CoolWhite.DS_StringLight_CoolWhite",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Green.DS_StringLight_Green",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Heart.DS_StringLight_Heart",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Icicle.DS_StringLight_Icicle",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_LanternLarge.DS_StringLight_LanternLarge",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_LanternSmall.DS_StringLight_LanternSmall",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_ModernMulticolor.DS_StringLight_ModernMulticolor",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Neon.DS_StringLight_Neon",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Orange.DS_StringLight_Orange",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Pink.DS_StringLight_Pink",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Purple.DS_StringLight_Purple",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Red.DS_StringLight_Red",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_RedGreen.DS_StringLight_RedGreen",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Stars.DS_StringLight_Stars",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_Vintage01.DS_StringLight_Vintage01",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WarmWhite.DS_StringLight_WarmWhite",
    "/Game/Blueprints/DecorationData/Cables/StringLights/DS_StringLight_WhiteFlicker.DS_StringLight_WhiteFlicker",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Blue.DS_Ornament_Blue",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Gold.DS_Ornament_Gold",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Green.DS_Ornament_Green",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Pink.DS_Ornament_Pink",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Red.DS_Ornament_Red",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_Stripe.DS_Ornament_Stripe",
    "/Game/Blueprints/DecorationData/Ornaments/DS_Ornament_White.DS_Ornament_White",
    "/Game/Blueprints/Decorations/Props/BigOrnament/DS_Prop_BigOrnament.DS_Prop_BigOrnament",
    "/Game/Blueprints/Decorations/Props/CandyCane/DS_Prop_CandyCane.DS_Prop_CandyCane",
    "/Game/Blueprints/Decorations/Props/CandyCaneLight/DS_Prop_CandyCaneLight.DS_Prop_CandyCaneLight",
    "/Game/Blueprints/Decorations/Props/Cookies/DS_Prop_Cookies.DS_Prop_Cookies",
    "/Game/Blueprints/Decorations/Props/Gingerbread/DS_Prop_Gingerbread.DS_Prop_Gingerbread",
    "/Game/Blueprints/Decorations/Props/GingerbreadHouse/DS_Prop_GingerbreadHouse.DS_Prop_GingerbreadHouse",
    "/Game/Blueprints/Decorations/Props/Gumdrop/DS_Prop_Gumdrop.DS_Prop_Gumdrop",
    "/Game/Blueprints/Decorations/Props/Hat/DS_Prop_Hat.DS_Prop_Hat",
    "/Game/Blueprints/Decorations/Props/HotChocolate/DS_Prop_HotChocolate.DS_Prop_HotChocolate",
    "/Game/Blueprints/Decorations/Props/Icicles/DS_Prop_Icicles.DS_Prop_Icicles",
    "/Game/Blueprints/Decorations/Props/Lantern/DS_Prop_Lantern.DS_Prop_Lantern",
    "/Game/Blueprints/Decorations/Props/Lollipop/DS_Prop_Lollipop_CandyCane.DS_Prop_Lollipop_CandyCane",
    "/Game/Blueprints/Decorations/Props/Lollipop/DS_Prop_Lollipop_Rainbow.DS_Prop_Lollipop_Rainbow",
    "/Game/Blueprints/Decorations/Props/Menorah/DS_Prop_Menorah.DS_Prop_Menorah",
    "/Game/Blueprints/Decorations/Props/Mistletoe/DS_Prop_Mistletoe.DS_Prop_Mistletoe",
    "/Game/Blueprints/Decorations/Props/Nutcracker/DS_Prop_Nutcracker.DS_Prop_Nutcracker",
    "/Game/Blueprints/Decorations/Props/OrnamentLight/DS_Prop_OrnamentLight.DS_Prop_OrnamentLight",
    "/Game/Blueprints/Decorations/Props/Plush/DS_Prop_Plush.DS_Prop_Plush",
    "/Game/Blueprints/Decorations/Props/Poinsettia/DS_Prop_Poinsettia.DS_Prop_Poinsettia",
    "/Game/Blueprints/Decorations/Props/PoinsettiaSmall/DS_Prop_PoinsettiaSmall.DS_Prop_PoinsettiaSmall",
    "/Game/Blueprints/Decorations/Props/Present/DS_Prop_Present01.DS_Prop_Present01",
    "/Game/Blueprints/Decorations/Props/PresentSack/DS_Prop_PresentSack.DS_Prop_PresentSack",
    "/Game/Blueprints/Decorations/Props/Ribbon/DS_Prop_Ribbon.DS_Prop_Ribbon",
    "/Game/Blueprints/Decorations/Props/Snowflake/DS_Prop_Snowflake.DS_Prop_Snowflake",
    "/Game/Blueprints/Decorations/Props/Snowglobe/DS_Prop_Snowglobe01.DS_Prop_Snowglobe01",
    "/Game/Blueprints/Decorations/Props/Snowman/DS_Prop_Snowman.DS_Prop_Snowman",
    "/Game/Blueprints/Decorations/Props/Star/DS_Prop_Star.DS_Prop_Star",
    "/Game/Blueprints/Decorations/Props/StarLight/DS_Prop_Starlight.DS_Prop_Starlight",
    "/Game/Blueprints/Decorations/Props/Stocking/DS_Prop_Stocking.DS_Prop_Stocking",
    "/Game/Blueprints/Decorations/Props/Train/DS_Prop_Train.DS_Prop_Train",
    "/Game/Blueprints/Decorations/Props/TreeLight/DS_Prop_TreeLight.DS_Prop_TreeLight",
    "/Game/Blueprints/Decorations/Props/TreeLight02/DS_Prop_TreeLight02.DS_Prop_TreeLight02",
    "/Game/Blueprints/Decorations/Props/Wreath01/DS_Prop_Wreath01.DS_Prop_Wreath01",
    "/Game/Blueprints/Decorations/Props/Wreath02/DS_Prop_Wreath02.DS_Prop_Wreath02",
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_Lollipop_Heart.DS_Prop_Lollipop_Heart",
    "/Game/Meshes/Decorations/ValentinesLunar/DS_Prop_NeonHeart.DS_Prop_NeonHeart",
    "/Game/Meshes/Decorations/ValentinesLunar/Lantern/DS_Ornament_LunarLantern.DS_Ornament_LunarLantern",
];

/// All 36 verified shipping clothing items `(asset_path, section)` (`Body = 0`, `Neck = 1`, `Head = 2`).
pub const ALL_CLOTHING_ITEM_PATHS: &[(&str, u8)] = &[
    ("/Game/Blueprints/Clothing/ClothingItems/Body/0Default/CI_Body_DEFAULT.CI_Body_DEFAULT", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/CharacterOutfits/Dolly/CL_Overalls.CL_Overalls", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/CharacterOutfits/Firefighter/CL_Firefighter.CL_Firefighter", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/ChristmasTree/CL_Body_ChristmasTreeSuit.CL_Body_ChristmasTreeSuit", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/Default_SweaterVersion/CL_DefaultCoatSweaterVersion.CL_DefaultCoatSweaterVersion", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/ElfSuit/PDA_CL_ElfSuit.PDA_CL_ElfSuit", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/SantaSuit/PDA_CL_SantaSuit.PDA_CL_SantaSuit", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/Sweater1/CI_Body_Sweater_Flowers1.CI_Body_Sweater_Flowers1", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/Sweater2/CI_Body_Sweater_Flowers2.CI_Body_Sweater_Flowers2", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/Sweater3/CI_Body_Sweater_Striped.CI_Body_Sweater_Striped", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Body/Sweater4/CI_Body_Sweater_Christmas.CI_Body_Sweater_Christmas", 0),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/0Default/CI_Head_DEFAULT.CI_Head_DEFAULT", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/3DGlasses/CL_3DGlasses.CL_3DGlasses", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/Beanie/CL_Beanie.CL_Beanie", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/EarMuffs/CL_EarMuffs.CL_EarMuffs", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/GrouchoGlasses/CL_GrouchoGlasses.CL_GrouchoGlasses", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/Headphones/CL_Headphones.CL_Headphones", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/MotorcycleHelmet/CI_Head_MotorcycleHelmet.CI_Head_MotorcycleHelmet", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/PropellerHat/CL_PropellerHat.CL_PropellerHat", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/Reindeer/CL_Reindeer.CL_Reindeer", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/SantaHat/CL_Hat_Santa.CL_Hat_Santa", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/ScottHat/CL_ScottHat.CL_ScottHat", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/SkiMask1/CI_Head_SkiMask1.CI_Head_SkiMask1", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/Sunglasses/CL_Sunglasses.CL_Sunglasses", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Head/WizardHat/CL_WizardHat.CL_WizardHat", 2),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/0Default/CI_Neck_DEFAULT.CI_Neck_DEFAULT", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/Bowtie/CL_Bowtie.CL_Bowtie", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/CandycaneNecklace/CL_CandycaneNecklace.CL_CandycaneNecklace", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/ChristmasCollar/CL_ChristmasCollar.CL_ChristmasCollar", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/ElfCollar/CL_ElfCollar.CL_ElfCollar", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/LightNecklace/CL_LightNecklace.CL_LightNecklace", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/OrnamentNecklace/CL_OrnamentNecklace.CL_OrnamentNecklace", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/Scarf01/CI_Neck_Scarf01.CI_Neck_Scarf01", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/Scarf02/CI_Neck_Scarf02.CI_Neck_Scarf02", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/Scarf03/CL_Scarf03.CL_Scarf03", 1),
    ("/Game/Blueprints/Clothing/ClothingItems/Neck/Scarf04/CL_Scarf04.CL_Scarf04", 1),
];

/// Validates a clothing asset path.
///
/// Accepts `CL_*`, `CI_*`, and `PDA_CL_*` clothing items across Body/Neck/Head
/// (all 36 verified shipping items, including `PDA_CL_ElfSuit` and `PDA_CL_SantaSuit`).
pub fn is_valid_clothing_asset_path(path: &str) -> bool {
    if has_forbidden_path_chars(path) {
        return false;
    }
    if !path.starts_with("/Game/Blueprints/Clothing/ClothingItems/") {
        return false;
    }
    let asset = path.rsplit('/').next().unwrap_or("");
    let stem = asset.split('.').next().unwrap_or("");
    stem.strip_prefix("CL_").is_some_and(|rest| !rest.is_empty())
        || stem.strip_prefix("CI_").is_some_and(|rest| !rest.is_empty())
        || stem
            .strip_prefix("PDA_CL_")
            .is_some_and(|rest| !rest.is_empty())
}

/// Validates a decoration style (`DS_*`) asset path.
///
/// Accepts all 66 verified styles, including `/Game/Meshes/Decorations/ValentinesLunar/`.
pub fn is_valid_decoration_style_path(path: &str) -> bool {
    if has_forbidden_path_chars(path) {
        return false;
    }
    const ALLOWED_PREFIXES: &[&str] = &[
        "/Game/Blueprints/DecorationData/",
        "/Game/Blueprints/Decorations/",
        "/Game/Blueprints/Cables/",
        "/Game/Meshes/Decorations/",
    ];
    if !ALLOWED_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return false;
    }
    let asset = path.rsplit('/').next().unwrap_or("");
    let stem = asset.split('.').next().unwrap_or("");
    stem.strip_prefix("DS_").is_some_and(|rest| !rest.is_empty())
}

/// Validates a decoration actor class path (`BP_Decoration_*` / `BP_Dec_*`).
pub fn is_valid_decoration_class_path(path: &str) -> bool {
    if has_forbidden_path_chars(path) {
        return false;
    }
    const ALLOWED_PREFIXES: &[&str] = &[
        "/Game/Blueprints/Cables/",
        "/Game/Blueprints/Decorations/",
        "/Game/Blueprints/DecorationData/",
        "/Game/Meshes/Decorations/",
    ];
    if !ALLOWED_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return false;
    }
    let asset = path.rsplit('/').next().unwrap_or("");
    let stem = asset.split('.').next().unwrap_or("");
    stem.strip_prefix("BP_Decoration")
        .is_some_and(|rest| !rest.is_empty() && rest != "_")
        || stem
            .strip_prefix("BP_Dec_")
            .is_some_and(|rest| !rest.is_empty())
}

/// All 15 verified story LevelSequences + Bink movie cutscene prefixes.
pub const STORY_CUTSCENE_NAMES: &[&str] = &[
    "LS_01a_ArrivingHome",
    "LS_01b_BarnScene",
    "LS_01_CamMoveFromBarn",
    "LS_01_ReturnCamToPlayer",
    "LS_HomeTutEnd",
    "LS_Suburb01Intro",
    "LS_EmileMeet",
    "LS_Market_EmileStandInteraction",
    "LS_PowersOut",
    "LS_TreeDecorateStart",
    "LS_StormHome",
    "LS_Tower",
    "LS_Market02_Intro",
    "LS_TowerIntro",
    "Lutt_OpeningDrive_v03",
    "Lutt_OpeningDrive_v04",
    "FMS_OpeningDrive_Bnk",
];

/// Ambient `BPSequences` that MUST NEVER lock input or trigger Vote-to-Skip.
pub const AMBIENT_BP_SEQUENCES: &[&str] = &[
    "Sequence_Bathroom",
    "Sequence_Sledding",
    "Skating01",
];

/// Returns true iff a sequence name/path is a real story cutscene eligible for sync & Vote-to-Skip.
///
/// Explicitly blacklists `^LS_Inactive`, `^CinemaLoop_`, `^Seq_Snoring`, `LS_MainMenu_Continue`,
/// synthetic fallback names (`LS_StoryCutscene`, `LS_Unknown`), local-only personal/tutorial
/// encounters (`Nora`, `Bellflower`), and all ambient `BPSequences` (`Sequence_Bathroom`,
/// `Sequence_Sledding`, `Skating01`).
pub fn is_story_cutscene_allowed(seq_name_or_path: &str) -> bool {
    if seq_name_or_path.chars().any(char::is_control) {
        return false;
    }
    let trimmed = seq_name_or_path.trim();
    if has_forbidden_path_chars(trimmed) {
        return false;
    }
    if trimmed.contains('/') && !trimmed.starts_with("/Game/") {
        return false;
    }
    if trimmed.contains("/BPSequences/") {
        return false;
    }
    let leaf = trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .split('.')
        .next()
        .unwrap_or(trimmed);

    let lower = trimmed.to_ascii_lowercase();
    if leaf.starts_with("LS_Inactive")
        || leaf.starts_with("CinemaLoop_")
        || leaf.starts_with("Seq_Snoring")
        || leaf == "LS_MainMenu_Continue"
        || leaf == "LS_StoryCutscene"
        || leaf == "LS_Unknown"
        || lower.contains("nora")
        || lower.contains("bellflower")
        || AMBIENT_BP_SEQUENCES.contains(&leaf)
    {
        return false;
    }

    STORY_CUTSCENE_NAMES.contains(&leaf)
        || leaf.strip_prefix("LS_").is_some_and(|rest| !rest.is_empty())
        || leaf.strip_suffix("_Bnk").is_some_and(|rest| !rest.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn story_cutscene_whitelist_rejects_synthetic_and_personal_scenes() {
        assert!(!is_story_cutscene_allowed("LS_StoryCutscene"));
        assert!(!is_story_cutscene_allowed(
            "/Game/Sequences/LS_StoryCutscene.LS_StoryCutscene"
        ));
        assert!(!is_story_cutscene_allowed("LS_Unknown"));
        assert!(!is_story_cutscene_allowed("LS_NoraIntro"));
        assert!(!is_story_cutscene_allowed("NoraShopTutorial"));
        assert!(!is_story_cutscene_allowed(
            "/Game/Sequences/Nora/LS_SuburbNora.LS_SuburbNora"
        ));
        assert!(!is_story_cutscene_allowed("LS_BellflowerHardwareIntro"));
        assert!(!is_story_cutscene_allowed("BellflowerTutorial"));
        assert!(!is_story_cutscene_allowed(
            "/Game/Sequences/Bellflower/LS_ShopIntro.LS_ShopIntro"
        ));

        assert!(is_story_cutscene_allowed("LS_Suburb01Intro"));
        assert!(is_story_cutscene_allowed("LS_01_CamMoveFromBarn"));
        assert!(is_story_cutscene_allowed("LS_TowerIntro"));
        assert!(is_story_cutscene_allowed(
            "/Game/Sequences/01_BarnTutorial/LS_01_CamMoveFromBarn.LS_01_CamMoveFromBarn"
        ));
    }
}
