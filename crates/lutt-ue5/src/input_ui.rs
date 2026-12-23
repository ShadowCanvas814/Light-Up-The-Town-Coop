//! Compiler-exact UE 5.4.4 Enhanced Input & CommonUI ABI struct layouts
//! for Enhanced Input and CommonUI glyph resolution.

use crate::const_assert;
use crate::types::{FDataTableRowHandle, FKey, FName, FVector, FVector2f, TArray, TMapRaw};
use crate::uobject::{UClass, UObject};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};

/// `ECommonInputType` (`UCommonInputSubsystem` / `UCommonInputBaseControllerData`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ECommonInputType {
    MouseAndKeyboard = 0,
    Gamepad = 1,
    Touch = 2,
    Count = 3,
}

/// `FEnhancedActionKeyMapping` (`sizeof = 0x50`).
#[repr(C)]
pub struct FEnhancedActionKeyMapping {
    pub triggers: TArray<*mut UObject>,
    pub modifiers: TArray<*mut UObject>,
    pub action: *const UObject,
    pub key: FKey,
    pub b_should_be_ignored: u8,
    pub setting_behavior: u8,
    pub _pad_42: [u8; 6],
    pub player_mappable_key_settings: *mut UObject,
}

impl FEnhancedActionKeyMapping {
    #[inline]
    pub const fn is_ignored(&self) -> bool {
        (self.b_should_be_ignored & 1) != 0
    }
}

/// `UInputMappingContext` (`Mappings` at `+0x30`).
#[repr(C)]
pub struct UInputMappingContext {
    pub base: UObject,
    pub _pad_28: [u8; 8],
    pub mappings: TArray<FEnhancedActionKeyMapping>,
}

/// `UInputModifierNegate` (`bX +0x28`, `bY +0x29`, `bZ +0x2A`).
#[repr(C)]
pub struct UInputModifierNegate {
    pub base: UObject,
    pub b_x: u8,
    pub b_y: u8,
    pub b_z: u8,
    pub _pad_2b: [u8; 5],
}

/// `UInputModifierScalar` (`Scalar: FVector` at `+0x28`).
#[repr(C)]
pub struct UInputModifierScalar {
    pub base: UObject,
    pub scalar: FVector,
}

/// `UInputModifierDeadZone` (`+0x28 LowerThreshold`, `+0x2C UpperThreshold`, `+0x30 Type`).
#[repr(C)]
pub struct UInputModifierDeadZone {
    pub base: UObject,
    pub lower_threshold: f32,
    pub upper_threshold: f32,
    pub dead_zone_type: u8,
    pub _pad_31: [u8; 7],
}

/// `UInputModifierSwizzleAxis` (`Order` at `+0x28`).
#[repr(C)]
pub struct UInputModifierSwizzleAxis {
    pub base: UObject,
    pub order: u8,
    pub _pad_29: [u8; 7],
}

/// `UCommonInputSubsystem` (`+0x91 CurrentInputType`, `+0x94 GamepadInputType`).
#[repr(C)]
pub struct UCommonInputSubsystem {
    pub base: UObject,
    pub _pad_28: [u8; 0x68],
    pub b_is_gamepad_simulated_click: u8,
    pub current_input_type: ECommonInputType,
    pub _pad_92: [u8; 2],
    pub gamepad_input_type: FName,
}

/// `UCommonInputPlatformSettings` (`+0x40..+0x70`).
#[repr(C)]
pub struct UCommonInputPlatformSettings {
    pub base: UObject,
    pub _pad_28: [u8; 0x18],
    pub default_input_type: ECommonInputType,
    pub b_supports_mouse_and_keyboard: u8,
    pub b_supports_touch: u8,
    pub b_supports_gamepad: u8,
    pub default_gamepad_name: FName,
    pub b_can_change_gamepad_type: u8,
    pub _pad_4d: [u8; 3],
    pub controller_data: TArray<u8>,
    pub controller_data_classes: TArray<*mut UClass>,
}

/// `FSlateBrush` (`sizeof = 0xD0`, 16-byte aligned; `ImageSize +0x18`, `ResourceObject +0x90`, `ResourceName +0x98`).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy)]
pub struct FSlateBrush {
    pub _head_00: [u8; 0x18],
    pub image_size: FVector2f,
    pub _mid_20: [u8; 0x70],
    pub resource_object: *mut UObject,
    pub resource_name: FName,
    pub _tail_a0: [u8; 0x30],
}

impl Default for FSlateBrush {
    fn default() -> Self {
        Self {
            _head_00: [0; 0x18],
            image_size: FVector2f::default(),
            _mid_20: [0; 0x70],
            resource_object: core::ptr::null_mut(),
            resource_name: FName::NONE,
            _tail_a0: [0; 0x30],
        }
    }
}

/// `FCommonInputKeyBrushConfiguration` (`sizeof = 0xF0`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FCommonInputKeyBrushConfiguration {
    pub key: FKey,
    pub _pad_18: [u8; 8],
    pub key_brush: FSlateBrush,
}

/// `UCommonInputBaseControllerData` (`+0x28 InputType`, `+0x2C GamepadName`, `+0xC8 InputBrushDataMap`).
#[repr(C)]
pub struct UCommonInputBaseControllerData {
    pub base: UObject,
    pub input_type: ECommonInputType,
    pub _pad_29: [u8; 3],
    pub gamepad_name: FName,
    pub _pad_34: [u8; 0x94],
    pub input_brush_data_map: TArray<FCommonInputKeyBrushConfiguration>,
}

/// `FCommonInputTypeInfo` (`sizeof = 0x100`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FCommonInputTypeInfo {
    pub key: FKey,
    pub override_state: u8,
    pub b_action_requires_hold: u8,
    pub _pad_1a: [u8; 2],
    pub hold_time: f32,
    pub _pad_20: [u8; 0x10],
    pub override_brush: FSlateBrush,
}

/// `FCommonInputActionDataBase` (DataTable row layout for `InputActionTable*`).
#[repr(C)]
pub struct FCommonInputActionDataBase {
    pub _base_and_names: [u8; 0x30],
    pub keyboard_input_type_info: FCommonInputTypeInfo,
    pub default_gamepad_input_type_info: FCommonInputTypeInfo,
    pub gamepad_input_overrides: TMapRaw,
}

/// `UCommonActionWidget` (`+0x270 IconRimBrush`, `+0x340 InputActions`, `+0x350 EnhancedInputAction`).
#[repr(C)]
pub struct UCommonActionWidget {
    pub base: UObject,
    pub _pad_28: [u8; 0x248],
    pub icon_rim_brush: FSlateBrush,
    pub input_actions: TArray<FDataTableRowHandle>,
    pub enhanced_input_action: *mut UObject,
}

/// `FStaticConstructObjectParameters` opaque stack buffer sized safely for UE 5.4.4
/// (initialized via `FStaticConstructObjectParameters::ctor` at `0x012e5bf0`).
#[repr(C, align(8))]
pub struct FStaticConstructObjectParameters {
    pub class: *const UClass,
    pub outer: *mut UObject,
    pub name: FName,
    pub set_flags: u32,
    pub internal_set_flags: i32,
    pub b_copy_transients_from_class_defaults: u8,
    pub b_assume_template_is_archetype: u8,
    pub _pad_22: [u8; 6],
    pub template: *mut UObject,
    pub instance_graph: *mut c_void,
    pub external_package: *mut c_void,
    pub _tail: [u8; 0x40],
}

// Compile-time UE 5.4.4 Enhanced Input and CommonUI ABI assertions
const_assert!(offset_of!(UInputMappingContext, mappings) == 0x30);

const_assert!(size_of::<FEnhancedActionKeyMapping>() == 0x50);
const_assert!(offset_of!(FEnhancedActionKeyMapping, triggers) == 0x00);
const_assert!(offset_of!(FEnhancedActionKeyMapping, modifiers) == 0x10);
const_assert!(offset_of!(FEnhancedActionKeyMapping, action) == 0x20);
const_assert!(offset_of!(FEnhancedActionKeyMapping, key) == 0x28);
const_assert!(offset_of!(FEnhancedActionKeyMapping, b_should_be_ignored) == 0x40);
const_assert!(offset_of!(FEnhancedActionKeyMapping, setting_behavior) == 0x41);
const_assert!(offset_of!(FEnhancedActionKeyMapping, player_mappable_key_settings) == 0x48);

const_assert!(offset_of!(UInputModifierNegate, b_x) == 0x28);
const_assert!(offset_of!(UInputModifierNegate, b_y) == 0x29);
const_assert!(offset_of!(UInputModifierNegate, b_z) == 0x2A);
const_assert!(offset_of!(UInputModifierScalar, scalar) == 0x28);
const_assert!(offset_of!(UInputModifierDeadZone, lower_threshold) == 0x28);
const_assert!(offset_of!(UInputModifierDeadZone, upper_threshold) == 0x2C);
const_assert!(offset_of!(UInputModifierDeadZone, dead_zone_type) == 0x30);
const_assert!(offset_of!(UInputModifierSwizzleAxis, order) == 0x28);

const_assert!(offset_of!(UCommonInputSubsystem, current_input_type) == 0x91);
const_assert!(offset_of!(UCommonInputSubsystem, gamepad_input_type) == 0x94);

const_assert!(offset_of!(UCommonInputPlatformSettings, default_input_type) == 0x40);
const_assert!(offset_of!(UCommonInputPlatformSettings, b_supports_mouse_and_keyboard) == 0x41);
const_assert!(offset_of!(UCommonInputPlatformSettings, b_supports_touch) == 0x42);
const_assert!(offset_of!(UCommonInputPlatformSettings, b_supports_gamepad) == 0x43);
const_assert!(offset_of!(UCommonInputPlatformSettings, default_gamepad_name) == 0x44);
const_assert!(offset_of!(UCommonInputPlatformSettings, b_can_change_gamepad_type) == 0x4C);
const_assert!(offset_of!(UCommonInputPlatformSettings, controller_data) == 0x50);
const_assert!(offset_of!(UCommonInputPlatformSettings, controller_data_classes) == 0x60);

const_assert!(size_of::<FSlateBrush>() == 0xD0);
const_assert!(offset_of!(FSlateBrush, image_size) == 0x18);
const_assert!(offset_of!(FSlateBrush, resource_object) == 0x90);
const_assert!(offset_of!(FSlateBrush, resource_name) == 0x98);

const_assert!(size_of::<FCommonInputKeyBrushConfiguration>() == 0xF0);
const_assert!(offset_of!(FCommonInputKeyBrushConfiguration, key) == 0x00);
const_assert!(offset_of!(FCommonInputKeyBrushConfiguration, key_brush) == 0x20);

const_assert!(offset_of!(UCommonInputBaseControllerData, input_type) == 0x28);
const_assert!(offset_of!(UCommonInputBaseControllerData, gamepad_name) == 0x2C);
const_assert!(offset_of!(UCommonInputBaseControllerData, input_brush_data_map) == 0xC8);

const_assert!(size_of::<FCommonInputTypeInfo>() == 0x100);
const_assert!(offset_of!(FCommonInputTypeInfo, key) == 0x00);
const_assert!(offset_of!(FCommonInputTypeInfo, override_state) == 0x18);
const_assert!(offset_of!(FCommonInputTypeInfo, b_action_requires_hold) == 0x19);
const_assert!(offset_of!(FCommonInputTypeInfo, hold_time) == 0x1C);
const_assert!(offset_of!(FCommonInputTypeInfo, override_brush) == 0x30);

const_assert!(offset_of!(FCommonInputActionDataBase, keyboard_input_type_info) == 0x30);
const_assert!(offset_of!(FCommonInputActionDataBase, default_gamepad_input_type_info) == 0x130);
const_assert!(offset_of!(FCommonInputActionDataBase, gamepad_input_overrides) == 0x230);

const_assert!(offset_of!(UCommonActionWidget, icon_rim_brush) == 0x270);
const_assert!(offset_of!(UCommonActionWidget, input_actions) == 0x340);
const_assert!(offset_of!(UCommonActionWidget, enhanced_input_action) == 0x350);
