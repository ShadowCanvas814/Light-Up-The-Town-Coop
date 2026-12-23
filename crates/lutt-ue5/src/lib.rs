//! `lutt-ue5`: UE 5.4.4 Shipping AOB scanner, assembly-verified ABI structs,
//! `FWeakObjectPtr`, `FNamePool`, `FMemory`, `FProperty` reflection,
//! `ImportBufferAsTexture2D`, and MinHook core hooks for Light Up The Town.

pub mod aob;
pub mod aob_table;
pub mod fname;
pub mod hooks;
pub mod input_ui;
pub mod memory;
pub mod reflection;
pub mod texture;
pub mod types;
pub mod uobject;

pub use aob::{
    is_critical_symbol_name, scan_all_symbols, scan_pe_bytes, scan_specs_in_text, AobEntry,
    AobReport, EngineGlobals,
};
pub use aob_table::{AobSpec, ResolveMode, SymbolSlot, VERIFIED_AOBS};
pub use fname::{fname_from_str, fname_to_ue_fstring, global_name_pool, is_name_pool_initialized, FNameEntry, FNameEntryHeader, FNamePool};
pub use hooks::{
    call_original_process_event, clear_callbacks_and_stats, hook_stats, install_core_hooks,
    install_detour, invoke_process_event, invoke_process_event_with_filter, is_in_mod_call,
    register_process_event_callback, register_tick_callback, remove_core_hooks, remove_detour,
    with_mod_call_guard, ModCallGuard, ProcessEventCallback, TickCallback,
};
pub use input_ui::{
    ECommonInputType, FCommonInputActionDataBase, FCommonInputKeyBrushConfiguration,
    FCommonInputTypeInfo, FEnhancedActionKeyMapping, FSlateBrush, FStaticConstructObjectParameters,
    UCommonActionWidget, UCommonInputBaseControllerData, UCommonInputPlatformSettings,
    UCommonInputSubsystem, UInputMappingContext, UInputModifierDeadZone, UInputModifierNegate,
    UInputModifierScalar, UInputModifierSwizzleAxis,
};
pub use memory::{is_readable_range, FMemory, UeFString, DEFAULT_ALIGNMENT};
pub use reflection::{
    find_function, find_function_on_class, find_object_by_name, find_property, read_bool_property,
    resolve_property_offset, static_construct_object, static_find_object,
    static_find_object_fast_safe, static_load_object, write_bool_property, BoolPropertyMeta,
    PropertyCache, PropertyInfo,
};
pub use texture::{
    import_buffer_as_rooted_texture2d, import_buffer_as_texture2d, resolve_import_buffer_targets,
    ImportBufferAsTexture2DParams,
};
pub use types::{
    slate_visibility, text_justify, EFindName, FCriticalSection, FDataTableRowHandle,
    FFontOutlineSettings, FGuid, FKey, FLinearColor, FModifyContextOptions, FName, FQuat, FRWLock,
    FRotator, FSlateColor, FSlateFontInfo, FString, FText, FTransform, FVector, FVector2D,
    FVector2f, FWeakObjectPtr, TArray, TMapRaw, TSharedPtr,
};
pub use uobject::{
    class_sizes, engine_offsets, field_cast_flags, function_flags, internal_flags, object_flags,
    FArrayProperty, FBoolProperty, FChunkedFixedUObjectArray, FField, FFieldClass, FFieldVariant,
    FImplementedInterface, FObjectPropertyBase, FProperty, FStructProperty, FUObjectArray,
    FUObjectItem, UClass, UField, UFunction, UObject, UPackage, UScriptStruct, UStruct,
    UOBJECT_PROCESS_EVENT_VTABLE_OFFSET, UOBJECT_PROCESS_EVENT_VTABLE_SLOT, UOBJECT_VTABLE_RVA,
};

use core::mem::size_of;

/// Minimum `GUObjectArray.ObjObjects.NumElements` required before treating engine boot as ready
/// for UE 5.4.4.
pub const ENGINE_READY_MIN_UOBJECTS: i32 = 5000;

/// Live readiness and hook heartbeat telemetry snapshot.
#[derive(Debug, Clone, Copy, Default)]
pub struct EngineSnapshot {
    pub name_pool_init: bool,
    pub num_uobjects: i32,
    pub gworld_ptr: usize,
    pub gengine_ptr: usize,
    pub process_event_calls: u64,
    pub tick_calls: u64,
    pub last_delta_seconds: f32,
}

/// Safely sample `bNamePoolInitialized`, `GUObjectArray`, `GWorld`, `GEngine`, and hook counters.
pub fn engine_readiness_snapshot(g: &EngineGlobals) -> EngineSnapshot {
    let name_pool_init = is_name_pool_initialized(g);

    let num_uobjects = if g.guobject_array != 0
        && is_readable_range(g.guobject_array, size_of::<FUObjectArray>())
    {
        unsafe { (*(g.guobject_array as *const FUObjectArray)).num_elements() }
    } else {
        0
    };

    let gworld_slot = if g.gworld != 0 { g.gworld } else { g.gworld_alt };
    let gworld_ptr = if gworld_slot != 0 && is_readable_range(gworld_slot, size_of::<usize>()) {
        unsafe { *(gworld_slot as *const usize) }
    } else {
        0
    };

    let gengine_ptr = if g.gengine != 0 && is_readable_range(g.gengine, size_of::<usize>()) {
        unsafe { *(g.gengine as *const usize) }
    } else {
        0
    };

    let (process_event_calls, tick_calls, last_delta_seconds) = hook_stats();

    EngineSnapshot {
        name_pool_init,
        num_uobjects,
        gworld_ptr,
        gengine_ptr,
        process_event_calls,
        tick_calls,
        last_delta_seconds,
    }
}

/// Returns `true` once `bNamePoolInitialized == 1`, `GUObjectArray.NumElements > 5000`, and `GWorld != null`.
pub fn is_engine_ready(g: &EngineGlobals) -> bool {
    let snap = engine_readiness_snapshot(g);
    snap.name_pool_init && snap.num_uobjects > ENGINE_READY_MIN_UOBJECTS && snap.gworld_ptr != 0
}
