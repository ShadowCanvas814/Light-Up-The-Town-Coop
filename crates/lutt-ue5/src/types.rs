//! Core UE 5.4.4 Shipping `#[repr(C)]` primitive, math (LWC f64), container, and handle types.

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};

/// Compile-time assertion macro for UE 5.4.4 ABI sizes and field offsets.
#[macro_export]
macro_rules! const_assert {
    ($cond:expr $(,)?) => {
        const _: () = assert!($cond);
    };
    ($cond:expr, $($msg:tt)+) => {
        const _: () = assert!($cond, $($msg)+);
    };
}

/// Large World Coordinates (LWC) double-precision 3D vector (24 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FVector {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// LWC double-precision 2D vector (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FVector2D {
    pub x: f64,
    pub y: f64,
}

/// Single-precision 2D vector / `FDeprecateSlateVector2D` (8 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FVector2f {
    pub x: f32,
    pub y: f32,
}

/// UE 5.4.4 `FAnchors` (`sizeof = 0x20`, LWC double-precision `Minimum` & `Maximum`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FAnchors {
    pub minimum: FVector2D,
    pub maximum: FVector2D,
}

/// UE 5.4.4 `FMargin` (`sizeof = 0x10`, single-precision `Left`, `Top`, `Right`, `Bottom`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FMargin {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// LWC double-precision Euler rotator (24 bytes: Pitch, Yaw, Roll in degrees).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FRotator {
    pub pitch: f64,
    pub yaw: f64,
    pub roll: f64,
}

/// LWC double-precision quaternion (32 bytes, 16-byte aligned).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FQuat {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub w: f64,
}

impl Default for FQuat {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, z: 0.0, w: 1.0 }
    }
}

/// LWC double-precision transform (96 bytes, 16-byte aligned for SSE/AVX `VectorRegister4Double`).
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FTransform {
    pub rotation: FQuat,
    pub translation: FVector,
    pub _pad0: f64,
    pub scale3d: FVector,
    pub _pad1: f64,
}

impl Default for FTransform {
    fn default() -> Self {
        Self {
            rotation: FQuat::default(),
            translation: FVector::default(),
            _pad0: 0.0,
            scale3d: FVector { x: 1.0, y: 1.0, z: 1.0 },
            _pad1: 0.0,
        }
    }
}

/// RGBA linear float color (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FLinearColor {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

/// UE 5.4.4 `FSlateColor` (`sizeof = 0x14`, align 4; verified via Shipping EXE UHT `0x148217dd8`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FSlateColor {
    pub specified_color: FLinearColor,
    pub color_use_rule: u8,
    pub _pad: [u8; 3],
}

impl FSlateColor {
    /// `ESlateColorStylingMode::UseColor_Specified = 0`.
    pub const USE_COLOR_SPECIFIED: u8 = 0;

    #[inline]
    pub const fn specified(color: FLinearColor) -> Self {
        Self {
            specified_color: color,
            color_use_rule: Self::USE_COLOR_SPECIFIED,
            _pad: [0; 3],
        }
    }
}

/// UE 5.4.4 `FFontOutlineSettings` (`sizeof = 0x20`, verified via Shipping EXE UHT `0x148217810`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FFontOutlineSettings {
    pub outline_size: i32,
    pub b_mitered_corners: u8,
    pub b_separate_fill_alpha: u8,
    pub b_apply_outline_to_drop_shadows: u8,
    pub _pad_07: u8,
    pub outline_material: *mut c_void,
    pub outline_color: FLinearColor,
}

impl Default for FFontOutlineSettings {
    fn default() -> Self {
        Self {
            outline_size: 0,
            b_mitered_corners: 0,
            b_separate_fill_alpha: 0,
            b_apply_outline_to_drop_shadows: 0,
            _pad_07: 0,
            outline_material: core::ptr::null_mut(),
            outline_color: FLinearColor { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
        }
    }
}

/// UE 5.4.4 `FSlateFontInfo` (`sizeof = 0x60`, verified via Shipping EXE UHT `0x148217848`).
///
/// Always keep `composite_font` null when passing by value through `ProcessEvent` so UE's
/// parameter teardown never decrements a borrowed `TSharedPtr`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FSlateFontInfo {
    pub font_object: *const c_void,
    pub font_material: *mut c_void,
    pub outline_settings: FFontOutlineSettings,
    pub composite_font: TSharedPtr<c_void>,
    pub typeface_font_name: FName,
    pub size: f32,
    pub letter_spacing: i32,
    pub skew_amount: f32,
    pub b_force_monospaced: u8,
    pub _pad_55: [u8; 3],
    pub monospaced_width: f32,
    pub _pad_5c: u32,
}

impl FSlateFontInfo {
    #[inline]
    pub fn with_font_and_size(font_object: *const c_void, size: f32) -> Self {
        Self {
            font_object,
            font_material: core::ptr::null_mut(),
            outline_settings: FFontOutlineSettings::default(),
            composite_font: TSharedPtr::default(),
            typeface_font_name: FName::NONE,
            size,
            letter_spacing: 0,
            skew_amount: 0.0,
            b_force_monospaced: 0,
            _pad_55: [0; 3],
            monospaced_width: 1.0,
            _pad_5c: 0,
        }
    }
}

/// UE 5.4.4 `ESlateVisibility` byte values (verified via Shipping EXE).
pub mod slate_visibility {
    pub const VISIBLE: u8 = 0;
    pub const COLLAPSED: u8 = 1;
    pub const HIDDEN: u8 = 2;
    pub const HIT_TEST_INVISIBLE: u8 = 3;
    pub const SELF_HIT_TEST_INVISIBLE: u8 = 4;
}

/// UE 5.4.4 `ETextJustify::Type` byte values (verified via Shipping EXE).
pub mod text_justify {
    pub const LEFT: u8 = 0;
    pub const CENTER: u8 = 1;
    pub const RIGHT: u8 = 2;
}

/// Unreal Engine 128-bit GUID (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FGuid {
    pub a: u32,
    pub b: u32,
    pub c: u32,
    pub d: u32,
}

/// UE `TArray<T>` layout (16 bytes on x64).
#[repr(C)]
#[derive(Debug)]
pub struct TArray<T> {
    pub data: *mut T,
    pub num: i32,
    pub max: i32,
}

impl<T> Clone for TArray<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for TArray<T> {}

impl<T> Default for TArray<T> {
    fn default() -> Self {
        Self { data: core::ptr::null_mut(), num: 0, max: 0 }
    }
}

impl<T> TArray<T> {
    #[inline]
    pub fn len(&self) -> usize {
        if self.num <= 0 || self.data.is_null() { 0 } else { self.num as usize }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrow elements as a shared slice.
    ///
    /// # Safety
    /// Caller must ensure `self.data` points to `self.num` valid initialized `T`s on the game thread.
    #[inline]
    pub unsafe fn as_slice(&self) -> &[T] {
        let len = self.len();
        if len == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(self.data, len)
        }
    }

    /// Borrow elements as a mutable slice.
    ///
    /// # Safety
    /// Caller must ensure exclusive game-thread access to `self.data` for `self.num` elements.
    #[inline]
    pub unsafe fn as_mut_slice(&mut self) -> &mut [T] {
        let len = self.len();
        if len == 0 {
            &mut []
        } else {
            core::slice::from_raw_parts_mut(self.data, len)
        }
    }
}

/// UE `FString` (`TArray<u16>` UTF-16LE with trailing NUL when non-empty).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FString {
    pub data: TArray<u16>,
}

impl FString {
    /// Decode a live UE `FString` into a Rust `String`.
    ///
    /// # Safety
    /// `self.data` must be a valid UE `TArray<u16>`.
    pub unsafe fn to_rust_string(&self) -> String {
        let slice = self.data.as_slice();
        let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
        String::from_utf16_lossy(trimmed)
    }
}

/// UE 5.4.4 Shipping `FName` (`WITH_CASE_PRESERVING_NAME = 0`, 8 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FName {
    pub comparison_index: u32,
    pub number: u32,
}

impl FName {
    pub const NONE: Self = Self { comparison_index: 0, number: 0 };

    #[inline]
    pub const fn is_none(self) -> bool {
        self.comparison_index == 0 && self.number == 0
    }
}

/// `EFindName` parameter to `FName::FName(const wchar_t*, EFindName)`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EFindName {
    Find = 0,
    Add = 1,
}

/// UE 5.4 `FText` ABI container (16 bytes: intrusive `ITextData*` + `uint32 Flags` + pad).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FText {
    pub text_data: *mut c_void,
    pub flags: u32,
    pub _pad: u32,
}

impl FText {
    /// Returns `true` when `text_data` points to a non-null UE `ITextData` instance.
    /// Zero-initialized `FText` values are invalid in UE5 and crash inside `FText::Rebuild`.
    #[inline]
    pub fn is_valid(&self) -> bool {
        !self.text_data.is_null()
    }
}

impl Default for FText {
    fn default() -> Self {
        Self {
            text_data: core::ptr::null_mut(),
            flags: 0,
            _pad: 0,
        }
    }
}

/// UE `FWeakObjectPtr` (8 bytes). Always store this across frames instead of raw `UObject*`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FWeakObjectPtr {
    pub object_index: i32,
    pub object_serial_number: i32,
}

impl FWeakObjectPtr {
    pub const INVALID: Self = Self { object_index: -1, object_serial_number: 0 };

    #[inline]
    pub const fn is_explicitly_null(self) -> bool {
        self.object_index < 0 || self.object_serial_number <= 0
    }
}

/// UE `TSharedPtr<T>` (16 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct TSharedPtr<T> {
    pub object: *mut T,
    pub shared_ref_count: *mut c_void,
}

impl<T> Clone for TSharedPtr<T> {
    fn clone(&self) -> Self { *self }
}
impl<T> Copy for TSharedPtr<T> {}
impl<T> Default for TSharedPtr<T> {
    fn default() -> Self {
        Self { object: core::ptr::null_mut(), shared_ref_count: core::ptr::null_mut() }
    }
}

/// UE `FKey` (`0x18` bytes: `FName KeyName` + `TSharedPtr<FKeyDetails>`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FKey {
    pub key_name: FName,
    pub key_details: TSharedPtr<c_void>,
}

/// UE `FDataTableRowHandle` (`0x10` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FDataTableRowHandle {
    pub data_table: *mut c_void,
    pub row_name: FName,
}

impl Default for FDataTableRowHandle {
    fn default() -> Self {
        Self { data_table: core::ptr::null_mut(), row_name: FName::NONE }
    }
}

/// UE `FModifyContextOptions` bitfield (1 byte).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FModifyContextOptions {
    pub bits: u8,
}

impl FModifyContextOptions {
    pub const fn new(
        ignore_all_pressed_until_release: bool,
        force_immediately: bool,
        notify_user_settings: bool,
    ) -> Self {
        let mut b = 0u8;
        if ignore_all_pressed_until_release { b |= 1 << 0; }
        if force_immediately { b |= 1 << 1; }
        if notify_user_settings { b |= 1 << 2; }
        Self { bits: b }
    }
}

/// Opaque UE `TMap` / `TSet` raw storage (`0x50` bytes on Win64).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct TMapRaw {
    pub raw: [u8; 0x50],
}

impl Default for TMapRaw {
    fn default() -> Self { Self { raw: [0; 0x50] } }
}

/// Windows `SRWLOCK` / UE `FRWLock` (8 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FRWLock {
    pub ptr: usize,
}

/// Windows `CRITICAL_SECTION` / UE `FCriticalSection` (`0x28` bytes on Win64).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FCriticalSection {
    pub raw: [u8; 0x28],
}

impl Default for FCriticalSection {
    fn default() -> Self { Self { raw: [0; 0x28] } }
}

// Compile-time ABI assertions for core types
const_assert!(size_of::<FVector>() == 0x18);
const_assert!(size_of::<FRotator>() == 0x18);
const_assert!(size_of::<FVector2D>() == 0x10);
const_assert!(size_of::<FVector2f>() == 0x08);
const_assert!(size_of::<FQuat>() == 0x20 && align_of::<FQuat>() == 16);
const_assert!(size_of::<FTransform>() == 0x60 && align_of::<FTransform>() == 16);
const_assert!(offset_of!(FTransform, rotation) == 0x00);
const_assert!(offset_of!(FTransform, translation) == 0x20);
const_assert!(offset_of!(FTransform, scale3d) == 0x40);
const_assert!(size_of::<TArray<u8>>() == 0x10);
const_assert!(size_of::<FString>() == 0x10);
const_assert!(size_of::<FName>() == 0x08);
const_assert!(size_of::<FText>() == 0x10);
const_assert!(offset_of!(FText, text_data) == 0x00);
const_assert!(offset_of!(FText, flags) == 0x08);
const_assert!(size_of::<FWeakObjectPtr>() == 0x08);
const_assert!(size_of::<TSharedPtr<c_void>>() == 0x10);
const_assert!(size_of::<FKey>() == 0x18);
const_assert!(offset_of!(FKey, key_name) == 0x00);
const_assert!(offset_of!(FKey, key_details) == 0x08);
const_assert!(size_of::<FDataTableRowHandle>() == 0x10);
const_assert!(size_of::<TMapRaw>() == 0x50);
const_assert!(size_of::<FRWLock>() == 0x08);
const_assert!(size_of::<FCriticalSection>() == 0x28);
const_assert!(size_of::<FSlateColor>() == 0x14 && align_of::<FSlateColor>() == 4);
const_assert!(offset_of!(FSlateColor, specified_color) == 0x00);
const_assert!(offset_of!(FSlateColor, color_use_rule) == 0x10);
const_assert!(size_of::<FFontOutlineSettings>() == 0x20);
const_assert!(offset_of!(FFontOutlineSettings, outline_material) == 0x08);
const_assert!(offset_of!(FFontOutlineSettings, outline_color) == 0x10);
const_assert!(size_of::<FSlateFontInfo>() == 0x60);
const_assert!(offset_of!(FSlateFontInfo, font_object) == 0x00);
const_assert!(offset_of!(FSlateFontInfo, outline_settings) == 0x10);
const_assert!(offset_of!(FSlateFontInfo, typeface_font_name) == 0x40);
const_assert!(offset_of!(FSlateFontInfo, size) == 0x48);
const_assert!(offset_of!(FSlateFontInfo, letter_spacing) == 0x4C);
const_assert!(offset_of!(FSlateFontInfo, skew_amount) == 0x50);
const_assert!(offset_of!(FSlateFontInfo, monospaced_width) == 0x58);
const_assert!(size_of::<FAnchors>() == 0x20);
const_assert!(offset_of!(FAnchors, minimum) == 0x00);
const_assert!(offset_of!(FAnchors, maximum) == 0x10);
const_assert!(size_of::<FMargin>() == 0x10);
const_assert!(offset_of!(FMargin, left) == 0x00);
const_assert!(offset_of!(FMargin, top) == 0x04);
const_assert!(offset_of!(FMargin, right) == 0x08);
const_assert!(offset_of!(FMargin, bottom) == 0x0C);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fanchors_and_fmargin_abi_matches_ue54() {
        assert_eq!(size_of::<FAnchors>(), 0x20);
        assert_eq!(offset_of!(FAnchors, minimum), 0x00);
        assert_eq!(offset_of!(FAnchors, maximum), 0x10);
        assert_eq!(size_of::<FMargin>(), 0x10);
        assert_eq!(offset_of!(FMargin, left), 0x00);
        assert_eq!(offset_of!(FMargin, top), 0x04);
        assert_eq!(offset_of!(FMargin, right), 0x08);
        assert_eq!(offset_of!(FMargin, bottom), 0x0C);
    }

    #[test]
    fn ftext_abi_matches_ue54() {
        assert_eq!(size_of::<FText>(), 0x10);
        assert_eq!(offset_of!(FText, text_data), 0x00);
        assert_eq!(offset_of!(FText, flags), 0x08);
        assert!(!FText::default().is_valid());
    }
}
