//! Dynamic UE 5.4.4 `FProperty` reflection offset resolver, `UFunction` lookup,
//! and native `StaticFindObject` / `StaticLoadObject` / `StaticConstructObject` wrappers.

use crate::aob::EngineGlobals;
use crate::fname::FNamePool;
use crate::input_ui::FStaticConstructObjectParameters;
use crate::types::FName;
use crate::uobject::{
    field_cast_flags, FBoolProperty, FProperty, FUObjectArray, UClass, UFunction, UObject, UStruct,
};
use core::ffi::c_void;
use std::collections::HashMap;

/// Metadata extracted from a UE 5.4.4 `FBoolProperty`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoolPropertyMeta {
    pub field_size: u8,
    pub byte_offset: u8,
    pub byte_mask: u8,
    pub field_mask: u8,
}

/// Reflected metadata for a resolved `FProperty`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyInfo {
    pub name: String,
    pub offset: usize,
    pub element_size: i32,
    pub array_dim: i32,
    pub property_flags: u64,
    pub bool_meta: Option<BoolPropertyMeta>,
}

/// Walk `UStruct::child_properties` (and `super_struct` chain) to locate an `FProperty` by name.
///
/// # Safety
/// `struct_ptr` and `pool` must be valid live UE objects (game thread).
pub unsafe fn find_property(
    struct_ptr: *const UStruct,
    pool: &FNamePool,
    prop_name: &str,
) -> Option<*const FProperty> {
    let mut cur = struct_ptr;
    while !cur.is_null() {
        let mut field = (*cur).child_properties;
        while !field.is_null() {
            let is_prop = (*field).class_private.is_null()
                || ((*(*field).class_private).cast_flags & field_cast_flags::CASTCLASS_FPROPERTY) != 0;
            if is_prop {
                if let Some(name) = pool.resolve_name((*field).name_private) {
                    if name == prop_name {
                        return Some(field as *const FProperty);
                    }
                }
            }
            field = (*field).next;
        }
        cur = (*cur).super_struct;
    }
    None
}

/// Resolve an `FProperty` on `struct_ptr` into structured offset and bool-bitfield metadata.
///
/// # Safety
/// `struct_ptr` and `pool` must be valid live UE objects (game thread).
pub unsafe fn resolve_property_offset(
    struct_ptr: *const UStruct,
    pool: &FNamePool,
    prop_name: &str,
) -> Option<PropertyInfo> {
    let prop_ptr = find_property(struct_ptr, pool, prop_name)?;
    let prop = &*prop_ptr;
    let is_bool = if !prop.base.class_private.is_null() {
        let cls = &*prop.base.class_private;
        (cls.cast_flags & field_cast_flags::CASTCLASS_FBOOL_PROPERTY) != 0
            || pool.resolve_name(cls.name).as_deref() == Some("BoolProperty")
    } else {
        false
    };
    let bool_meta = if is_bool {
        let bp = &*(prop_ptr as *const FBoolProperty);
        Some(BoolPropertyMeta {
            field_size: bp.field_size,
            byte_offset: bp.byte_offset,
            byte_mask: bp.byte_mask,
            field_mask: bp.field_mask,
        })
    } else {
        None
    };
    Some(PropertyInfo {
        name: prop_name.to_string(),
        offset: prop.offset_internal.max(0) as usize,
        element_size: prop.element_size,
        array_dim: prop.array_dim,
        property_flags: prop.property_flags,
        bool_meta,
    })
}

/// Read a native or packed-bitfield `FBoolProperty` value from `instance`.
///
/// # Safety
/// `instance` must point to a valid object whose type matches `info`.
pub unsafe fn read_bool_property(instance: *const u8, info: &PropertyInfo) -> Option<bool> {
    let meta = info.bool_meta?;
    let byte_ptr = instance.add(info.offset + meta.byte_offset as usize);
    Some((*byte_ptr & meta.byte_mask) != 0)
}

/// Write a native or packed-bitfield `FBoolProperty` value on `instance` (matching UE `SetPropertyValue`).
///
/// # Safety
/// `instance` must point to a valid writable object whose type matches `info`.
pub unsafe fn write_bool_property(instance: *mut u8, info: &PropertyInfo, value: bool) -> bool {
    let Some(meta) = info.bool_meta else {
        return false;
    };
    let byte_ptr = instance.add(info.offset + meta.byte_offset as usize);
    let cur = *byte_ptr;
    *byte_ptr = (cur & !meta.field_mask) | if value { meta.byte_mask } else { 0 };
    true
}

/// Walk `UStruct::children` (and `super_struct` chain) to locate a `UFunction` by name.
///
/// # Safety
/// `struct_ptr` and `pool` must be valid live UE objects (game thread).
pub unsafe fn find_function(
    struct_ptr: *const UStruct,
    pool: &FNamePool,
    func_name: &str,
) -> Option<*mut UFunction> {
    let mut cur = struct_ptr;
    while !cur.is_null() {
        let mut child = (*cur).children;
        while !child.is_null() {
            if let Some(name) = pool.resolve_name((*child).base.name_private) {
                if name == func_name {
                    return Some(child as *mut UFunction);
                }
            }
            child = (*child).next;
        }
        cur = (*cur).super_struct;
    }
    None
}

/// Locate a `UFunction` on a `UClass`, walking both its `super_struct` hierarchy AND every
/// implemented `UInterface` listed in `UClass::interfaces` (such as
/// `EnhancedInputSubsystemInterface::RequestRebuildControlMappings`).
///
/// # Safety
/// `cls` and `pool` must be valid live UE objects (game thread).
pub unsafe fn find_function_on_class(
    cls: *const UClass,
    pool: &FNamePool,
    func_name: &str,
) -> Option<*mut UFunction> {
    if cls.is_null() {
        return None;
    }
    if let Some(f) = find_function(&(*cls).base, pool, func_name) {
        return Some(f);
    }
    let mut cur_cls = cls;
    while !cur_cls.is_null() {
        let ifaces = (*cur_cls).interfaces.as_slice();
        for iface in ifaces {
            if !iface.class.is_null() {
                if let Some(f) = find_function(&(*iface.class).base, pool, func_name) {
                    return Some(f);
                }
            }
        }
        cur_cls = (*cur_cls).base.super_struct as *const UClass;
    }
    None
}

/// Linear scan of `GUObjectArray` for the first live `UObject` matching `target_name`.
///
/// # Safety
/// Must be called on the UE game thread against initialized `array` and `pool`.
pub unsafe fn find_object_by_name(
    array: &FUObjectArray,
    pool: &FNamePool,
    target_name: &str,
) -> Option<*mut UObject> {
    let n = array.num_elements();
    for idx in 0..n {
        if let Some(obj) = array.get_object(idx) {
            if pool.resolve_name((*obj).name_private).as_deref() == Some(target_name) {
                return Some(obj);
            }
        }
    }
    None
}

/// Call UE `StaticFindObject(UClass*, UObject* Outer, const wchar_t* Name, bool bExactClass)` (`0x012fe5d0`).
///
/// # Safety
/// Must be called on the UE game thread after engine initialization.
pub unsafe fn static_find_object(
    g: &EngineGlobals,
    class: *mut UClass,
    outer: *mut UObject,
    name: &str,
    exact_class: bool,
) -> *mut UObject {
    if g.static_find_object == 0 {
        return core::ptr::null_mut();
    }
    type FnStaticFind = unsafe extern "C" fn(*mut UClass, *mut UObject, *const u16, u8) -> *mut UObject;
    let func: FnStaticFind = core::mem::transmute(g.static_find_object);
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    wide.push(0);
    func(class, outer, wide.as_ptr(), u8::from(exact_class))
}

/// Call UE `StaticFindObjectFastSafe` (`0x012fe880`).
///
/// # Safety
/// Must be called on the UE game thread after engine initialization.
pub unsafe fn static_find_object_fast_safe(
    g: &EngineGlobals,
    class: *mut UClass,
    outer: *mut UObject,
    name: FName,
    exact_class: bool,
) -> *mut UObject {
    if g.static_find_object_fast_safe == 0 {
        return core::ptr::null_mut();
    }
    type FnFastSafe = unsafe extern "C" fn(*mut UClass, *mut UObject, FName, u8, u32, i32) -> *mut UObject;
    let func: FnFastSafe = core::mem::transmute(g.static_find_object_fast_safe);
    func(class, outer, name, u8::from(exact_class), 0, 0)
}

/// Call UE `StaticLoadObjectInternal` (`0x012fede0`, 8 args).
///
/// # Safety
/// Must be called on the UE game thread after engine initialization.
pub unsafe fn static_load_object(
    g: &EngineGlobals,
    class: *mut UClass,
    outer: *mut UObject,
    name: &str,
) -> *mut UObject {
    if g.static_load_object == 0 {
        return core::ptr::null_mut();
    }
    type FnLoad = unsafe extern "C" fn(
        *mut UClass,
        *mut UObject,
        *const u16,
        *const u16,
        u32,
        *mut c_void,
        u8,
        *mut c_void,
    ) -> *mut UObject;
    let func: FnLoad = core::mem::transmute(g.static_load_object);
    let mut wide: Vec<u16> = name.encode_utf16().collect();
    wide.push(0);
    func(class, outer, wide.as_ptr(), core::ptr::null(), 0, core::ptr::null_mut(), 1, core::ptr::null_mut())
}

/// Construct a new `UObject` via `FStaticConstructObjectParameters::ctor` (`0x012e5bf0`) +
/// `StaticConstructObject_Internal` (`0x012fcbb0`).
///
/// # Safety
/// Must be called on the UE game thread with a valid `class` pointer.
pub unsafe fn static_construct_object(
    g: &EngineGlobals,
    class: *const UClass,
    outer: *mut UObject,
    name: FName,
) -> Result<*mut UObject, String> {
    if g.fstatic_construct_object_params_ctor == 0 || g.static_construct_object_internal == 0 {
        return Err("StaticConstructObject symbols not resolved".to_string());
    }
    if class.is_null() {
        return Err("class pointer is null".to_string());
    }
    type FnParamsCtor = unsafe extern "C" fn(*mut FStaticConstructObjectParameters, *const UClass);
    type FnConstruct = unsafe extern "C" fn(*const FStaticConstructObjectParameters) -> *mut UObject;
    let ctor: FnParamsCtor = core::mem::transmute(g.fstatic_construct_object_params_ctor);
    let construct: FnConstruct = core::mem::transmute(g.static_construct_object_internal);

    let mut params: FStaticConstructObjectParameters = core::mem::zeroed();
    ctor(&mut params, class);
    params.outer = outer;
    params.name = name;
    let obj = construct(&params);
    if obj.is_null() {
        Err("StaticConstructObject_Internal returned null".to_string())
    } else {
        Ok(obj)
    }
}

/// Reflection cache that resolves and self-verifies `FProperty` offsets against expected constants.
#[derive(Debug, Default)]
pub struct PropertyCache {
    entries: HashMap<(String, String), PropertyInfo>,
}

impl PropertyCache {
    pub fn new() -> Self {
        Self { entries: HashMap::new() }
    }

    /// Resolve (or retrieve cached) `PropertyInfo` for `(class_label, prop_name)`.
    ///
    /// # Safety
    /// `struct_ptr` and `pool` must be valid live UE objects (game thread).
    pub unsafe fn get_or_resolve(
        &mut self,
        class_label: &str,
        struct_ptr: *const UStruct,
        pool: &FNamePool,
        prop_name: &str,
    ) -> Option<&PropertyInfo> {
        let key = (class_label.to_string(), prop_name.to_string());
        if !self.entries.contains_key(&key) {
            let info = resolve_property_offset(struct_ptr, pool, prop_name)?;
            self.entries.insert(key.clone(), info);
        }
        self.entries.get(&key)
    }

    /// Resolve a property and verify its offset matches the documented `VERIFIED_OFFSETS` value.
    ///
    /// # Safety
    /// `struct_ptr` and `pool` must be valid live UE objects (game thread).
    pub unsafe fn verify_offset(
        &mut self,
        class_label: &str,
        struct_ptr: *const UStruct,
        pool: &FNamePool,
        prop_name: &str,
        expected_offset: usize,
    ) -> Result<&PropertyInfo, String> {
        let info = self
            .get_or_resolve(class_label, struct_ptr, pool, prop_name)
            .ok_or_else(|| format!("property {class_label}::{prop_name} not found"))?;
        if info.offset != expected_offset {
            return Err(format!(
                "offset mismatch for {class_label}::{prop_name}: expected {expected_offset:#x}, got {:#x}",
                info.offset
            ));
        }
        Ok(info)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
