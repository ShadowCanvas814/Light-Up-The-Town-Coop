//! Runtime PNG/RGBA texture importer wrapping `UKismetRenderingLibrary::ImportBufferAsTexture2D`
//! (`execImportBufferAsTexture2D` verified at `0x0376dfa0`, invoked via `UObject::ProcessEvent`).

use crate::aob::EngineGlobals;
use crate::const_assert;
use crate::fname::global_name_pool;
use crate::hooks::invoke_process_event;
use crate::memory::FMemory;
use crate::reflection::{find_function, find_object_by_name, static_find_object};
use crate::types::TArray;
use crate::uobject::{FUObjectArray, UFunction, UObject};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};

/// Exact UE 5.4.4 `UObject::ProcessEvent` parameter block for
/// `UKismetRenderingLibrary::ImportBufferAsTexture2D(UObject* WorldContextObject, const TArray<uint8>& Buffer) -> UTexture2D*`.
#[repr(C)]
pub struct ImportBufferAsTexture2DParams {
    pub world_context_object: *mut c_void,
    pub buffer: TArray<u8>,
    pub return_value: *mut UObject,
}

const_assert!(size_of::<ImportBufferAsTexture2DParams>() == 0x20);
const_assert!(offset_of!(ImportBufferAsTexture2DParams, world_context_object) == 0x00);
const_assert!(offset_of!(ImportBufferAsTexture2DParams, buffer) == 0x08);
const_assert!(offset_of!(ImportBufferAsTexture2DParams, return_value) == 0x18);

/// Resolve `Default__KismetRenderingLibrary` and its `ImportBufferAsTexture2D` `UFunction*`.
///
/// # Safety
/// Must be called on the UE game thread after `GUObjectArray` and `FNamePool` are initialized.
pub unsafe fn resolve_import_buffer_targets(
    g: &EngineGlobals,
) -> Result<(*mut UObject, *mut UFunction), String> {
    let mut cdo = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        "/Script/Engine.Default__KismetRenderingLibrary",
        false,
    );
    let mut func = static_find_object(
        g,
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        "/Script/Engine.KismetRenderingLibrary:ImportBufferAsTexture2D",
        false,
    ) as *mut UFunction;

    if cdo.is_null() || func.is_null() {
        if let Some(pool) = global_name_pool(g) {
            if g.guobject_array != 0 {
                let arr = &*(g.guobject_array as *const FUObjectArray);
                if cdo.is_null() {
                    if let Some(obj) = find_object_by_name(arr, pool, "Default__KismetRenderingLibrary") {
                        cdo = obj;
                    }
                }
                if func.is_null() && !cdo.is_null() && !(*cdo).class_private.is_null() {
                    if let Some(f) = find_function(&(*(*cdo).class_private).base, pool, "ImportBufferAsTexture2D") {
                        func = f;
                    }
                }
            }
        }
    }

    if cdo.is_null() {
        return Err("Default__KismetRenderingLibrary not found".to_string());
    }
    if func.is_null() {
        return Err("UKismetRenderingLibrary::ImportBufferAsTexture2D UFunction not found".to_string());
    }
    Ok((cdo, func))
}

/// Decode an in-memory PNG/JPEG/BMP image buffer into a live UE `UTexture2D*` via
/// `UKismetRenderingLibrary::ImportBufferAsTexture2D` (`UObject::ProcessEvent`).
///
/// # Safety
/// Must be called on the UE game thread with a valid `world_context` (e.g., live `GWorld` or `UUserWidget`).
pub unsafe fn import_buffer_as_texture2d(
    g: &EngineGlobals,
    world_context: *mut c_void,
    image_bytes: &[u8],
) -> Result<*mut UObject, String> {
    if image_bytes.is_empty() {
        return Err("import_buffer_as_texture2d: empty image buffer".to_string());
    }
    let mem = FMemory::from_globals(g);
    if !mem.is_valid() {
        return Err("import_buffer_as_texture2d: FMemory symbols not resolved".to_string());
    }

    let (cdo, func) = resolve_import_buffer_targets(g)?;
    let parms_size = (*func).parms_size as usize;
    if parms_size != 0 && parms_size < size_of::<ImportBufferAsTexture2DParams>() {
        return Err(format!(
            "ImportBufferAsTexture2D ParmsSize too small: {parms_size:#x}"
        ));
    }

    let ue_buf = mem.malloc(image_bytes.len(), 1) as *mut u8;
    if ue_buf.is_null() {
        return Err("import_buffer_as_texture2d: FMemory::Malloc failed".to_string());
    }
    core::ptr::copy_nonoverlapping(image_bytes.as_ptr(), ue_buf, image_bytes.len());

    let mut params = ImportBufferAsTexture2DParams {
        world_context_object: world_context,
        buffer: TArray {
            data: ue_buf,
            num: image_bytes.len() as i32,
            max: image_bytes.len() as i32,
        },
        return_value: core::ptr::null_mut(),
    };

    let call_res = invoke_process_event(
        g,
        cdo as *mut c_void,
        func as *mut c_void,
        &mut params as *mut ImportBufferAsTexture2DParams as *mut c_void,
    );

    if !params.buffer.data.is_null() {
        mem.free(params.buffer.data as *mut c_void);
    }

    call_res?;
    if params.return_value.is_null() {
        Err("ImportBufferAsTexture2D returned null UTexture2D*".to_string())
    } else {
        Ok(params.return_value)
    }
}

/// Import `image_bytes` into a `UTexture2D*` and immediately pin it in UE's GC `RootSet`.
///
/// # Safety
/// Must be called on the UE game thread with a valid `world_context`.
pub unsafe fn import_buffer_as_rooted_texture2d(
    g: &EngineGlobals,
    world_context: *mut c_void,
    image_bytes: &[u8],
) -> Result<*mut UObject, String> {
    let tex = import_buffer_as_texture2d(g, world_context, image_bytes)?;
    if g.guobject_array != 0 {
        let arr = &*(g.guobject_array as *const FUObjectArray);
        arr.add_to_root(tex);
    }
    Ok(tex)
}
