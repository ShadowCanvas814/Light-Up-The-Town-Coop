//! Assembly-verified UE 5.4.4 Shipping UObject, FUObjectArray, UStruct, UClass, UFunction,
//! and FField/FProperty ABI layouts for UE 5.4.4.

use crate::const_assert;
use crate::types::{FCriticalSection, FName, FRWLock, FWeakObjectPtr, TArray, TMapRaw};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicI32, Ordering};

/// Verified `UObject` vtable slot for `ProcessEvent` (`0x4D` -> `+0x268`).
pub const UOBJECT_PROCESS_EVENT_VTABLE_SLOT: usize = 0x4D;
pub const UOBJECT_PROCESS_EVENT_VTABLE_OFFSET: usize = 0x268;
pub const UOBJECT_VTABLE_RVA: usize = 0x0669_4CA0;

/// Compiler `sizeof(T)` for key UE 5.4.4 Shipping classes.
pub mod class_sizes {
    pub const USCRIPT_STRUCT: usize = 0xC0;
    pub const UPACKAGE: usize = 0x80;
    pub const UWORLD: usize = 0x8F8;
    pub const ULEVEL: usize = 0x318;
    pub const AACTOR: usize = 0x290;
    pub const APAWN: usize = 0x318;
    pub const ACHARACTER: usize = 0x670;
    pub const APLAYER_CONTROLLER: usize = 0x858;
    pub const UGAME_INSTANCE: usize = 0x1C0;
    pub const UENGINE: usize = 0x10A0;
    pub const UGAME_ENGINE: usize = 0x10F8;
    pub const UGAME_VIEWPORT_CLIENT: usize = 0x3B0;
    pub const UUSER_WIDGET: usize = 0x2E0;
    pub const UCOMMON_USER_WIDGET: usize = 0x308;
    pub const UCOMMON_ACTIVATABLE_WIDGET: usize = 0x430;
    pub const UNET_DRIVER: usize = 0x8C8;
    pub const UIP_NET_DRIVER: usize = 0x978;
    pub const USTEAM_NET_DRIVER: usize = 0x980;
}

/// Field offsets for key engine runtime classes.
pub mod engine_offsets {
    pub const UWORLD_PERSISTENT_LEVEL: usize = 0x30;
    pub const UWORLD_NET_DRIVER: usize = 0x38;
    pub const UENGINE_GAME_VIEWPORT: usize = 0xA80;
    pub const UENGINE_WORLD_LIST: usize = 0xFA8;
    pub const FWORLD_CONTEXT_THIS_CURRENT_WORLD: usize = 0x2C0;
    pub const USTEAM_NET_DRIVER_IS_PASSTHROUGH: usize = 0x978;
}

/// Key UE 5.4.4 `EInternalObjectFlags` bits on `FUObjectItem::flags`.
pub mod internal_flags {
    pub const GARBAGE: i32 = 1 << 21;
    pub const REACHABLE_IN_CLUSTER: i32 = 1 << 23;
    pub const CLUSTER_ROOT: i32 = 1 << 24;
    pub const NATIVE: i32 = 1 << 25;
    pub const ASYNC: i32 = 1 << 26;
    pub const ASYNC_LOADING: i32 = 1 << 27;
    pub const UNREACHABLE: i32 = 1 << 28;
    pub const ROOT_SET: i32 = 1 << 30;
}

/// Key UE 5.4.4 `EObjectFlags` bits on `UObject::object_flags`.
pub mod object_flags {
    pub const RF_BEGIN_DESTROYED: u32 = 0x0000_8000;
    pub const RF_FINISH_DESTROYED: u32 = 0x0001_0000;
    pub const RF_DESTROYED_MASK: u32 = RF_BEGIN_DESTROYED | RF_FINISH_DESTROYED;
}

/// Key `UFunction::function_flags` bits.
pub mod function_flags {
    pub const FUNC_NATIVE: u32 = 0x0000_0400;
    pub const FUNC_UBERGRAPH_FUNCTION: u32 = 0x0000_8000;
    pub const FUNC_HAS_OUT_PARMS: u32 = 0x0040_0000;
}

/// Key `FFieldClass::cast_flags` bits.
pub mod field_cast_flags {
    pub const CASTCLASS_FPROPERTY: u64 = 0x0000_8000;
    pub const CASTCLASS_FBOOL_PROPERTY: u64 = 0x0000_0020_0000_0000;
}

/// Mod-side lazy serial allocator for freshly constructed `UObject`s whose
/// `FUObjectItem::serial_number` is still `0` (UE 5.4.4 allocates serial numbers lazily).
/// Starts at `0x4000_0001` so it never collides with UE's `MasterSerialNumber` (1..).
static NEXT_WEAK_SERIAL: AtomicI32 = AtomicI32::new(0x4000_0001);

/// Base `UObject` (`sizeof = 0x28`).
#[repr(C)]
pub struct UObject {
    pub vtable: *const *const c_void,
    pub object_flags: u32,
    pub internal_index: i32,
    pub class_private: *mut UClass,
    pub name_private: FName,
    pub outer_private: *mut UObject,
}

impl UObject {
    /// Returns true if this object's class inherits from `target_class`.
    ///
    /// # Safety
    /// Both `self` and `target_class` must be valid live UE objects.
    pub unsafe fn is_a(&self, target_class: *const UStruct) -> bool {
        if self.class_private.is_null() || target_class.is_null() {
            return false;
        }
        (&(*self.class_private).base).is_child_of(target_class)
    }

    /// Returns `true` if `RF_BeginDestroyed` or `RF_FinishDestroyed` is set on this `UObject`.
    #[inline]
    pub fn is_being_destroyed(&self) -> bool {
        (self.object_flags & object_flags::RF_DESTROYED_MASK) != 0
    }

    /// Capture a GC-safe `FWeakObjectPtr` referencing this object via `GUObjectArray`.
    ///
    /// In UE 5.4.4, freshly constructed `UObject`s start with `FUObjectItem::serial_number == 0`
    /// until lazily allocated. If `serial_number == 0`, this atomically CAS-allocates a fresh
    /// non-zero serial number in the mod-private range (`>= 0x4000_0001`) so `FWeakObjectPtr`
    /// resolves cleanly and still invalidates automatically upon GC destruction/zeroing.
    ///
    /// # Safety
    /// `self` and `array` must be valid live UE objects.
    pub unsafe fn to_weak(&self, array: &FUObjectArray) -> FWeakObjectPtr {
        if self.is_being_destroyed() {
            return FWeakObjectPtr::INVALID;
        }
        let Some(item) = array.get_item(self.internal_index) else {
            return FWeakObjectPtr::INVALID;
        };
        if item.object != (self as *const UObject as *mut UObject)
            || item.is_unreachable_or_garbage()
        {
            return FWeakObjectPtr::INVALID;
        }
        let serial = item.get_or_allocate_serial_number();
        if serial <= 0 {
            return FWeakObjectPtr::INVALID;
        }
        FWeakObjectPtr {
            object_index: self.internal_index,
            object_serial_number: serial,
        }
    }
}

/// Single entry inside `FUObjectArray` (`sizeof = 0x18`).
#[repr(C)]
pub struct FUObjectItem {
    pub object: *mut UObject,
    pub flags: i32,
    pub cluster_root_index: i32,
    pub serial_number: i32,
    pub _pad: i32,
}

impl FUObjectItem {
    #[inline]
    pub fn is_unreachable_or_garbage(&self) -> bool {
        (self.flags & (internal_flags::UNREACHABLE | internal_flags::GARBAGE)) != 0
    }

    /// Read `serial_number` atomically, lazily CAS-allocating a non-zero mod-private serial
    /// (`>= 0x4000_0001`) when `serial_number == 0`.
    ///
    /// # Safety
    /// Caller must hold a valid live `FUObjectItem` pointer on the game thread.
    pub unsafe fn get_or_allocate_serial_number(&self) -> i32 {
        let atomic = &*(&self.serial_number as *const i32 as *const AtomicI32);
        let cur = atomic.load(Ordering::Acquire);
        if cur > 0 {
            return cur;
        }
        if cur < 0 {
            return 0;
        }
        let mut candidate = NEXT_WEAK_SERIAL.fetch_add(1, Ordering::Relaxed);
        if candidate <= 0 || candidate >= 0x7FFF_FFFE {
            let _ = NEXT_WEAK_SERIAL.compare_exchange(
                candidate.wrapping_add(1),
                0x4000_0001,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            candidate = 0x4000_0001;
        }
        match atomic.compare_exchange(0, candidate, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => candidate,
            Err(existing) if existing > 0 => existing,
            Err(_) => 0,
        }
    }

    /// Atomically add `EInternalObjectFlags::RootSet` so GC keeps this object alive.
    ///
    /// # Safety
    /// Caller must hold a valid `FUObjectItem` pointer on the game thread.
    pub unsafe fn set_root_set(&self) {
        let atomic = &*(&self.flags as *const i32 as *const AtomicI32);
        atomic.fetch_or(internal_flags::ROOT_SET, Ordering::AcqRel);
    }

    /// Atomically clear `EInternalObjectFlags::RootSet`.
    ///
    /// # Safety
    /// Caller must hold a valid `FUObjectItem` pointer on the game thread.
    pub unsafe fn clear_root_set(&self) {
        let atomic = &*(&self.flags as *const i32 as *const AtomicI32);
        atomic.fetch_and(!internal_flags::ROOT_SET, Ordering::AcqRel);
    }
}

/// `FChunkedFixedUObjectArray` (`sizeof = 0x20`, chunk size `0x10000` = 65,536).
#[repr(C)]
pub struct FChunkedFixedUObjectArray {
    pub objects: *mut *mut FUObjectItem,
    pub pre_allocated_objects: *mut FUObjectItem,
    pub max_elements: i32,
    pub num_elements: i32,
    pub max_chunks: i32,
    pub num_chunks: i32,
}

impl FChunkedFixedUObjectArray {
    pub const ELEMENTS_PER_CHUNK: usize = 0x1_0000;
}

/// Global `GUObjectArray` (`0x084c1ed0`).
#[repr(C)]
pub struct FUObjectArray {
    pub obj_first_gc_index: i32,
    pub obj_last_non_gc_index: i32,
    pub max_objects_not_considered_by_gc: i32,
    pub open_for_disregard_for_gc: u8,
    pub _pad_0d: [u8; 3],
    pub obj_objects: FChunkedFixedUObjectArray,
    pub obj_objects_critical: FCriticalSection,
    pub obj_available_list: TArray<i32>,
}

impl FUObjectArray {
    #[inline]
    pub fn num_elements(&self) -> i32 {
        self.obj_objects.num_elements
    }

    /// Look up `FUObjectItem` by `InternalIndex`.
    ///
    /// # Safety
    /// `self` must point to an initialized UE `GUObjectArray` (read on game thread).
    pub unsafe fn get_item(&self, index: i32) -> Option<&FUObjectItem> {
        if index < 0 || index >= self.obj_objects.num_elements {
            return None;
        }
        let objects = self.obj_objects.objects;
        if objects.is_null() {
            return None;
        }
        let idx = index as usize;
        let chunk_idx = idx >> 16;
        let within = idx & 0xFFFF;
        if chunk_idx >= self.obj_objects.num_chunks.max(0) as usize {
            return None;
        }
        let chunk = *objects.add(chunk_idx);
        if chunk.is_null() {
            return None;
        }
        Some(&*chunk.add(within))
    }

    /// Resolve `InternalIndex` to a live non-garbage, non-destroying `UObject*`.
    ///
    /// # Safety
    /// Must be called on the UE game thread against a live `GUObjectArray`.
    pub unsafe fn get_object(&self, index: i32) -> Option<*mut UObject> {
        let item = self.get_item(index)?;
        if item.object.is_null()
            || item.is_unreachable_or_garbage()
            || (*item.object).is_being_destroyed()
        {
            return None;
        }
        Some(item.object)
    }

    /// Validate and resolve an `FWeakObjectPtr` to a live `UObject*`.
    ///
    /// # Safety
    /// Must be called on the UE game thread against a live `GUObjectArray`.
    pub unsafe fn resolve_weak(&self, weak: FWeakObjectPtr) -> Option<*mut UObject> {
        if weak.is_explicitly_null() {
            return None;
        }
        let item = self.get_item(weak.object_index)?;
        let serial = (&*(&item.serial_number as *const i32 as *const AtomicI32))
            .load(Ordering::Acquire);
        if serial != weak.object_serial_number
            || item.object.is_null()
            || item.is_unreachable_or_garbage()
            || (*item.object).is_being_destroyed()
        {
            return None;
        }
        Some(item.object)
    }

    /// Add `UObject` to GC RootSet so it is never collected.
    ///
    /// # Safety
    /// `obj` must be a valid registered `UObject*` on the game thread.
    pub unsafe fn add_to_root(&self, obj: *mut UObject) -> bool {
        if obj.is_null() || (*obj).is_being_destroyed() {
            return false;
        }
        if let Some(item) = self.get_item((*obj).internal_index) {
            if item.object == obj && !item.is_unreachable_or_garbage() {
                item.set_root_set();
                return true;
            }
        }
        false
    }

    /// Remove `UObject` from GC RootSet.
    ///
    /// # Safety
    /// `obj` must be a valid registered `UObject*` on the game thread.
    pub unsafe fn remove_from_root(&self, obj: *mut UObject) -> bool {
        if obj.is_null() {
            return false;
        }
        if let Some(item) = self.get_item((*obj).internal_index) {
            if item.object == obj {
                item.clear_root_set();
                return true;
            }
        }
        false
    }
}

/// `UField` (`sizeof = 0x30`).
#[repr(C)]
pub struct UField {
    pub base: UObject,
    pub next: *mut UField,
}

/// `UStruct` (`sizeof = 0xB0`).
#[repr(C)]
pub struct UStruct {
    pub base: UField,
    pub struct_base_chain_array: *mut *mut c_void,
    pub num_struct_bases_in_chain_minus_one: i32,
    pub _pad_3c: u32,
    pub super_struct: *mut UStruct,
    pub children: *mut UField,
    pub child_properties: *mut FField,
    pub properties_size: i32,
    pub min_alignment: i32,
    pub script: TArray<u8>,
    pub property_link: *mut FProperty,
    pub ref_link: *mut FProperty,
    pub destructor_link: *mut FProperty,
    pub post_construct_link: *mut FProperty,
    pub script_and_property_object_references: TArray<*mut UObject>,
    pub unresolved_script_properties: *mut c_void,
    pub unversioned_schema: *mut c_void,
}

impl UStruct {
    /// O(1) `IsChildOf` via `StructBaseChainArray`, falling back to `SuperStruct` walk.
    ///
    /// # Safety
    /// Both `self` and `some_base` must be valid live `UStruct` instances.
    pub unsafe fn is_child_of(&self, some_base: *const UStruct) -> bool {
        if some_base.is_null() {
            return false;
        }
        let base_ref = &*some_base;
        let base_idx = base_ref.num_struct_bases_in_chain_minus_one;
        if base_idx >= 0
            && self.num_struct_bases_in_chain_minus_one >= base_idx
            && !self.struct_base_chain_array.is_null()
        {
            let target_chain = (some_base as *const u8).add(offset_of!(UStruct, struct_base_chain_array)) as *mut c_void;
            if *self.struct_base_chain_array.add(base_idx as usize) == target_chain {
                return true;
            }
        }
        let mut cur: *const UStruct = self;
        while !cur.is_null() {
            if cur == some_base {
                return true;
            }
            cur = (*cur).super_struct;
        }
        false
    }
}

/// UE 5.4.4 `FImplementedInterface` (`sizeof = 0x10`) inside `UClass::interfaces`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FImplementedInterface {
    pub class: *mut UClass,
    pub pointer_offset: i32,
    pub b_implemented_by_k2: u8,
    pub _pad_0d: [u8; 3],
}

/// `UClass` (`sizeof = 0x200`).
#[repr(C)]
pub struct UClass {
    pub base: UStruct,
    pub class_constructor: *const c_void,
    pub class_vtable_helper_ctor_caller: *const c_void,
    pub cpp_class_static_functions: *const c_void,
    pub class_unique: i32,
    pub first_owned_class_rep: i32,
    pub b_cooked: u8,
    pub _pad_d1: [u8; 3],
    pub class_flags: u32,
    pub class_cast_flags: u64,
    pub class_within: *mut UClass,
    pub class_config_name: FName,
    pub class_reps: TArray<u8>,
    pub net_fields: TArray<*mut UField>,
    pub class_default_object: *mut UObject,
    pub _pad_118: [u8; 0x10],
    pub func_map: TMapRaw,
    pub func_map_lock: FRWLock,
    pub super_func_map: TMapRaw,
    pub super_func_map_lock: FRWLock,
    pub interfaces: TArray<FImplementedInterface>,
    pub _tail: [u8; 0x18],
}

/// `UFunction` (`sizeof = 0xE0`).
#[repr(C)]
pub struct UFunction {
    pub base: UStruct,
    pub function_flags: u32,
    pub num_parms: u8,
    pub _pad_b5: u8,
    pub parms_size: u16,
    pub return_value_offset: u16,
    pub rpc_id: u16,
    pub rpc_response_id: u16,
    pub _pad_be: u16,
    pub first_property_to_init: *mut FProperty,
    pub event_graph_function: *mut UFunction,
    pub event_graph_call_offset: i32,
    pub _pad_d4: u32,
    pub func: *const c_void,
}

/// `UScriptStruct` (`sizeof = 0xC0`).
#[repr(C)]
pub struct UScriptStruct {
    pub base: UStruct,
    pub struct_flags: u32,
    pub b_prepare_cpp_struct_ops_completed: u8,
    pub _pad_b5: [u8; 3],
    pub cpp_struct_ops: *mut c_void,
}

/// `UPackage` (`sizeof = 0x80`).
#[repr(C)]
pub struct UPackage {
    pub base: UObject,
    pub _tail: [u8; 0x58],
}

/// UE 5.4 tagged 8-byte `FFieldVariant` (bit 0 = `bIsUObject`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FFieldVariant {
    pub raw: usize,
}

impl FFieldVariant {
    #[inline]
    pub const fn is_uobject(self) -> bool {
        (self.raw & 1) != 0
    }

    #[inline]
    pub const fn as_ptr(self) -> *mut c_void {
        (self.raw & !1usize) as *mut c_void
    }
}

/// `FFieldClass` (`CastFlags` at `+0x10`).
#[repr(C)]
pub struct FFieldClass {
    pub name: FName,
    pub id: u64,
    pub cast_flags: u64,
    pub class_flags: u32,
    pub _pad_1c: u32,
    pub super_class: *mut FFieldClass,
}

/// UE 5.4 `FField` (`sizeof = 0x30`, `Next` at `+0x18`).
#[repr(C)]
pub struct FField {
    pub vtable: *const *const c_void,
    pub class_private: *mut FFieldClass,
    pub owner: FFieldVariant,
    pub next: *mut FField,
    pub name_private: FName,
    pub flags_private: u32,
    pub _pad_2c: u32,
}

/// UE 5.4 `FProperty` (`sizeof = 0x70`, `Offset_Internal` at `+0x44`).
#[repr(C)]
pub struct FProperty {
    pub base: FField,
    pub array_dim: i32,
    pub element_size: i32,
    pub property_flags: u64,
    pub rep_index: u16,
    pub blueprint_replication_condition: u8,
    pub _pad_43: u8,
    pub offset_internal: i32,
    pub property_link_next: *mut FProperty,
    pub next_ref: *mut FProperty,
    pub destructor_link_next: *mut FProperty,
    pub post_construct_link_next: *mut FProperty,
    pub rep_notify_func: FName,
}

/// UE 5.4 `FBoolProperty` (`sizeof = 0x78`).
#[repr(C)]
pub struct FBoolProperty {
    pub base: FProperty,
    pub field_size: u8,
    pub byte_offset: u8,
    pub byte_mask: u8,
    pub field_mask: u8,
    pub _pad_74: [u8; 4],
}

/// UE 5.4 `FObjectPropertyBase` (`PropertyClass` at `+0x70`).
#[repr(C)]
pub struct FObjectPropertyBase {
    pub base: FProperty,
    pub property_class: *mut UClass,
}

/// UE 5.4 `FStructProperty` (`Struct` at `+0x70`).
#[repr(C)]
pub struct FStructProperty {
    pub base: FProperty,
    pub struct_type: *mut UScriptStruct,
}

/// UE 5.4 `FArrayProperty` (`sizeof = 0x80`: `ArrayFlags` at `+0x70`, `Inner` at `+0x78`,
/// verified across `FArrayProperty` vtable `0x66c0830` including `AddCppProperty` `mov [rcx+0x78], rdx`).
#[repr(C)]
pub struct FArrayProperty {
    pub base: FProperty,
    pub array_flags: u32,
    pub _pad_74: u32,
    pub inner: *mut FProperty,
}

// Compile-time UE 5.4.4 ABI assertions
const_assert!(size_of::<UObject>() == 0x28);
const_assert!(offset_of!(UObject, vtable) == 0x00);
const_assert!(offset_of!(UObject, object_flags) == 0x08);
const_assert!(offset_of!(UObject, internal_index) == 0x0C);
const_assert!(offset_of!(UObject, class_private) == 0x10);
const_assert!(offset_of!(UObject, name_private) == 0x18);
const_assert!(offset_of!(UObject, outer_private) == 0x20);

const_assert!(size_of::<FUObjectItem>() == 0x18);
const_assert!(offset_of!(FUObjectItem, object) == 0x00);
const_assert!(offset_of!(FUObjectItem, flags) == 0x08);
const_assert!(offset_of!(FUObjectItem, cluster_root_index) == 0x0C);
const_assert!(offset_of!(FUObjectItem, serial_number) == 0x10);

const_assert!(offset_of!(FUObjectArray, obj_objects) == 0x10);
const_assert!(offset_of!(FUObjectArray, obj_objects_critical) == 0x30);
const_assert!(offset_of!(FUObjectArray, obj_available_list) == 0x58);
const_assert!(offset_of!(FChunkedFixedUObjectArray, objects) == 0x00);
const_assert!(offset_of!(FChunkedFixedUObjectArray, pre_allocated_objects) == 0x08);
const_assert!(offset_of!(FChunkedFixedUObjectArray, max_elements) == 0x10);
const_assert!(offset_of!(FChunkedFixedUObjectArray, num_elements) == 0x14);
const_assert!(offset_of!(FChunkedFixedUObjectArray, max_chunks) == 0x18);
const_assert!(offset_of!(FChunkedFixedUObjectArray, num_chunks) == 0x1C);

const_assert!(size_of::<UField>() == 0x30 && offset_of!(UField, next) == 0x28);
const_assert!(size_of::<UStruct>() == 0xB0);
const_assert!(offset_of!(UStruct, struct_base_chain_array) == 0x30);
const_assert!(offset_of!(UStruct, num_struct_bases_in_chain_minus_one) == 0x38);
const_assert!(offset_of!(UStruct, super_struct) == 0x40);
const_assert!(offset_of!(UStruct, children) == 0x48);
const_assert!(offset_of!(UStruct, child_properties) == 0x50);
const_assert!(offset_of!(UStruct, properties_size) == 0x58);
const_assert!(offset_of!(UStruct, min_alignment) == 0x5C);
const_assert!(offset_of!(UStruct, script) == 0x60);
const_assert!(offset_of!(UStruct, property_link) == 0x70);
const_assert!(offset_of!(UStruct, script_and_property_object_references) == 0x90);
const_assert!(offset_of!(UStruct, unversioned_schema) == 0xA8);

const_assert!(size_of::<UClass>() == 0x200);
const_assert!(offset_of!(UClass, class_constructor) == 0xB0);
const_assert!(offset_of!(UClass, class_unique) == 0xC8);
const_assert!(offset_of!(UClass, b_cooked) == 0xD0);
const_assert!(offset_of!(UClass, class_flags) == 0xD4);
const_assert!(offset_of!(UClass, class_cast_flags) == 0xD8);
const_assert!(offset_of!(UClass, class_within) == 0xE0);
const_assert!(offset_of!(UClass, class_reps) == 0xF0);
const_assert!(offset_of!(UClass, net_fields) == 0x100);
const_assert!(offset_of!(UClass, class_default_object) == 0x110);
const_assert!(offset_of!(UClass, func_map) == 0x128);
const_assert!(offset_of!(UClass, func_map_lock) == 0x178);
const_assert!(offset_of!(UClass, super_func_map) == 0x180);
const_assert!(offset_of!(UClass, super_func_map_lock) == 0x1D0);
const_assert!(size_of::<FImplementedInterface>() == 0x10);
const_assert!(offset_of!(FImplementedInterface, class) == 0x00);
const_assert!(offset_of!(FImplementedInterface, pointer_offset) == 0x08);
const_assert!(offset_of!(FImplementedInterface, b_implemented_by_k2) == 0x0C);
const_assert!(offset_of!(UClass, interfaces) == 0x1D8);

const_assert!(size_of::<UFunction>() == 0xE0);
const_assert!(offset_of!(UFunction, function_flags) == 0xB0);
const_assert!(offset_of!(UFunction, num_parms) == 0xB4);
const_assert!(offset_of!(UFunction, parms_size) == 0xB6);
const_assert!(offset_of!(UFunction, return_value_offset) == 0xB8);
const_assert!(offset_of!(UFunction, rpc_id) == 0xBA);
const_assert!(offset_of!(UFunction, rpc_response_id) == 0xBC);
const_assert!(offset_of!(UFunction, first_property_to_init) == 0xC0);
const_assert!(offset_of!(UFunction, event_graph_function) == 0xC8);
const_assert!(offset_of!(UFunction, event_graph_call_offset) == 0xD0);
const_assert!(offset_of!(UFunction, func) == 0xD8);

const_assert!(size_of::<UScriptStruct>() == 0xC0);
const_assert!(size_of::<UPackage>() == 0x80);

const_assert!(size_of::<FFieldVariant>() == 0x08);
const_assert!(size_of::<FField>() == 0x30);
const_assert!(offset_of!(FField, class_private) == 0x08);
const_assert!(offset_of!(FField, owner) == 0x10);
const_assert!(offset_of!(FField, next) == 0x18);
const_assert!(offset_of!(FField, name_private) == 0x20);
const_assert!(offset_of!(FField, flags_private) == 0x28);
const_assert!(offset_of!(FFieldClass, cast_flags) == 0x10);
const_assert!(offset_of!(FFieldClass, super_class) == 0x20);

const_assert!(size_of::<FProperty>() == 0x70);
const_assert!(offset_of!(FProperty, array_dim) == 0x30);
const_assert!(offset_of!(FProperty, element_size) == 0x34);
const_assert!(offset_of!(FProperty, property_flags) == 0x38);
const_assert!(offset_of!(FProperty, rep_index) == 0x40);
const_assert!(offset_of!(FProperty, offset_internal) == 0x44);
const_assert!(offset_of!(FProperty, property_link_next) == 0x48);
const_assert!(offset_of!(FProperty, rep_notify_func) == 0x68);

const_assert!(size_of::<FBoolProperty>() == 0x78);
const_assert!(offset_of!(FBoolProperty, field_size) == 0x70);
const_assert!(offset_of!(FBoolProperty, byte_offset) == 0x71);
const_assert!(offset_of!(FBoolProperty, byte_mask) == 0x72);
const_assert!(offset_of!(FBoolProperty, field_mask) == 0x73);
const_assert!(offset_of!(FObjectPropertyBase, property_class) == 0x70);
const_assert!(offset_of!(FStructProperty, struct_type) == 0x70);
const_assert!(size_of::<FArrayProperty>() == 0x80);
const_assert!(offset_of!(FArrayProperty, array_flags) == 0x70);
const_assert!(offset_of!(FArrayProperty, inner) == 0x78);
