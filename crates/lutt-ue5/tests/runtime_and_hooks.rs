//! Offline runtime unit tests: FNamePool, FUObjectArray + FWeakObjectPtr + RootSet,
//! FProperty / FBoolProperty reflection + PropertyCache, FMemory + UeFString + TArray,
//! EngineSnapshot readiness, and real MinHook detours with IN_MOD_CALL + catch_unwind.

use core::ffi::c_void;
use core::mem::zeroed;
use core::sync::atomic::{AtomicU32, Ordering};
use lutt_ue5::*;
use std::alloc::{alloc, dealloc, realloc, Layout};
use std::collections::HashMap;
use std::sync::Mutex;

#[test]
fn test_fname_pool_ansi_wide_and_numbered() {
    let mut block0 = vec![0u8; 256];
    let mut block1 = vec![0u8; 256];

    // Block 0, offset 4 -> byte 8: ANSI "Jump"
    let ansi = b"Jump";
    let hdr_ansi = FNameEntryHeader::pack(false, 7, ansi.len());
    block0[8..10].copy_from_slice(&hdr_ansi.raw.to_le_bytes());
    block0[10..14].copy_from_slice(ansi);

    // Block 1, offset 10 -> byte 20: UTF-16LE "Café"
    let wide: Vec<u16> = "Café".encode_utf16().collect();
    let hdr_wide = FNameEntryHeader::pack(true, 3, wide.len());
    block1[20..22].copy_from_slice(&hdr_wide.raw.to_le_bytes());
    for (i, u) in wide.iter().enumerate() {
        block1[22 + i * 2..24 + i * 2].copy_from_slice(&u.to_le_bytes());
    }

    let mut pool: FNamePool = unsafe { zeroed() };
    pool.current_block = 1;
    pool.blocks[0] = block0.as_mut_ptr();
    pool.blocks[1] = block1.as_mut_ptr();

    unsafe {
        assert_eq!(
            pool.resolve_name(FName { comparison_index: 4, number: 0 }).as_deref(),
            Some("Jump")
        );
        assert_eq!(
            pool.resolve_name(FName { comparison_index: 4, number: 1 }).as_deref(),
            Some("Jump_0")
        );
        assert_eq!(
            pool.resolve_name(FName { comparison_index: (1 << 16) | 10, number: 3 }).as_deref(),
            Some("Café_2")
        );
        assert!(pool.resolve_name(FName { comparison_index: 2 << 16, number: 0 }).is_none());
    }
}

#[test]
fn test_uobject_array_weak_ptr_root_set_and_readiness() {
    let mut obj0: UObject = unsafe { zeroed() };
    obj0.internal_index = 2;

    let mut chunk0: Vec<FUObjectItem> = (0..16).map(|_| unsafe { zeroed() }).collect();
    chunk0[2].object = &mut obj0;
    chunk0[2].serial_number = 42;
    chunk0[2].flags = internal_flags::NATIVE;

    let mut chunks = [chunk0.as_mut_ptr()];
    let mut arr: FUObjectArray = unsafe { zeroed() };
    arr.obj_objects.objects = chunks.as_mut_ptr();
    arr.obj_objects.num_elements = 5001;
    arr.obj_objects.max_elements = 65536;
    arr.obj_objects.num_chunks = 1;
    arr.obj_objects.max_chunks = 1;

    unsafe {
        let weak = obj0.to_weak(&arr);
        assert_eq!(weak, FWeakObjectPtr { object_index: 2, object_serial_number: 42 });
        assert_eq!(arr.resolve_weak(weak), Some(&mut obj0 as *mut UObject));
        // Wrong serial number -> rejected
        assert_eq!(arr.resolve_weak(FWeakObjectPtr { object_index: 2, object_serial_number: 99 }), None);
        // Add/Remove RootSet
        assert!(arr.add_to_root(&mut obj0));
        assert_ne!(chunk0[2].flags & internal_flags::ROOT_SET, 0);
        assert!(arr.remove_from_root(&mut obj0));
        assert_eq!(chunk0[2].flags & internal_flags::ROOT_SET, 0);
        // Mark garbage -> weak ref invalidated
        chunk0[2].flags |= internal_flags::GARBAGE;
        assert_eq!(arr.resolve_weak(weak), None);
    }

    // Engine readiness checks
    let mut b_init: u8 = 0;
    let mut gworld_val: usize = 0;
    let mut gengine_val: usize = 0x1234_5678;
    let b_init_ptr = &mut b_init as *mut u8;
    let gworld_ptr = &mut gworld_val as *mut usize;
    let g = EngineGlobals {
        b_name_pool_init: b_init_ptr as usize,
        guobject_array: &arr as *const FUObjectArray as usize,
        gworld: gworld_ptr as usize,
        gengine: &mut gengine_val as *mut usize as usize,
        ..Default::default()
    };
    assert!(!is_engine_ready(&g));
    unsafe { core::ptr::write_volatile(b_init_ptr, 1) };
    assert!(!is_engine_ready(&g)); // GWorld still 0
    unsafe { core::ptr::write_volatile(gworld_ptr, 0xCAFE_BABE) };
    assert!(is_engine_ready(&g));
    let snap = engine_readiness_snapshot(&g);
    assert!(snap.name_pool_init);
    assert_eq!(snap.num_uobjects, 5001);
    assert_eq!(snap.gworld_ptr, 0xCAFE_BABE);
    assert_eq!(snap.gengine_ptr, 0x1234_5678);
}

#[test]
fn test_reflection_property_resolution_bool_bitfields_and_cache() {
    let mut block0 = vec![0u8; 256];
    let write_name = |buf: &mut [u8], off_units: usize, s: &str| -> FName {
        let byte_off = off_units * 2;
        let hdr = FNameEntryHeader::pack(false, 1, s.len());
        buf[byte_off..byte_off + 2].copy_from_slice(&hdr.raw.to_le_bytes());
        buf[byte_off + 2..byte_off + 2 + s.len()].copy_from_slice(s.as_bytes());
        FName { comparison_index: off_units as u32, number: 0 }
    };
    let n_bool_cls = write_name(&mut block0, 1, "BoolProperty");
    let n_int_cls = write_name(&mut block0, 16, "IntProperty");
    let n_native_b = write_name(&mut block0, 32, "bNativeFlag");
    let n_bit_b = write_name(&mut block0, 48, "bBitFlag");
    let n_score = write_name(&mut block0, 64, "Score");

    let mut pool: FNamePool = unsafe { zeroed() };
    pool.blocks[0] = block0.as_mut_ptr();

    let mut bool_fcls: FFieldClass = unsafe { zeroed() };
    bool_fcls.name = n_bool_cls;
    bool_fcls.cast_flags = field_cast_flags::CASTCLASS_FPROPERTY | field_cast_flags::CASTCLASS_FBOOL_PROPERTY;

    let mut int_fcls: FFieldClass = unsafe { zeroed() };
    int_fcls.name = n_int_cls;
    int_fcls.cast_flags = field_cast_flags::CASTCLASS_FPROPERTY;

    let mut p_score: FProperty = unsafe { zeroed() };
    p_score.base.class_private = &mut int_fcls;
    p_score.base.name_private = n_score;
    p_score.offset_internal = 0x30;
    p_score.element_size = 4;
    p_score.array_dim = 1;

    let mut p_bit: FBoolProperty = unsafe { zeroed() };
    p_bit.base.base.class_private = &mut bool_fcls;
    p_bit.base.base.name_private = n_bit_b;
    p_bit.base.offset_internal = 0x40;
    p_bit.field_size = 1;
    p_bit.byte_offset = 1;
    p_bit.byte_mask = 0x08;
    p_bit.field_mask = 0x08;

    let mut p_native: FBoolProperty = unsafe { zeroed() };
    p_native.base.base.class_private = &mut bool_fcls;
    p_native.base.base.name_private = n_native_b;
    p_native.base.base.next = &mut p_bit as *mut FBoolProperty as *mut FField;
    p_native.base.offset_internal = 0x28;
    p_native.field_size = 1;
    p_native.byte_offset = 0;
    p_native.byte_mask = 0x01;
    p_native.field_mask = 0xFF;

    let mut base_struct: UStruct = unsafe { zeroed() };
    base_struct.child_properties = &mut p_score as *mut FProperty as *mut FField;

    let mut derived_struct: UStruct = unsafe { zeroed() };
    derived_struct.super_struct = &mut base_struct;
    derived_struct.child_properties = &mut p_native as *mut FBoolProperty as *mut FField;

    unsafe {
        assert!(derived_struct.is_child_of(&base_struct));
        assert!(!base_struct.is_child_of(&derived_struct));

        let mut cache = PropertyCache::new();
        let score_info = cache.verify_offset("Derived", &derived_struct, &pool, "Score", 0x30).unwrap().clone();
        assert_eq!(score_info.offset, 0x30);
        assert!(cache.verify_offset("Derived", &derived_struct, &pool, "Score", 0x34).is_err());

        let native_info = cache.get_or_resolve("Derived", &derived_struct, &pool, "bNativeFlag").unwrap().clone();
        let bit_info = cache.get_or_resolve("Derived", &derived_struct, &pool, "bBitFlag").unwrap().clone();

        let mut instance = [0u8; 0x60];
        instance[0x41] = 0b1010_0101; // neighboring bits set, bit 3 (0x08) clear

        assert_eq!(read_bool_property(instance.as_ptr(), &native_info), Some(false));
        assert!(write_bool_property(instance.as_mut_ptr(), &native_info, true));
        assert_eq!(instance[0x28], 1);
        assert_eq!(read_bool_property(instance.as_ptr(), &native_info), Some(true));

        assert_eq!(read_bool_property(instance.as_ptr(), &bit_info), Some(false));
        assert!(write_bool_property(instance.as_mut_ptr(), &bit_info, true));
        assert_eq!(instance[0x41], 0b1010_1101); // only bit 3 toggled
        assert_eq!(read_bool_property(instance.as_ptr(), &bit_info), Some(true));
        assert!(write_bool_property(instance.as_mut_ptr(), &bit_info, false));
        assert_eq!(instance[0x41], 0b1010_0101);
    }
}

static MOCK_ALLOCS: Mutex<Option<HashMap<usize, Layout>>> = Mutex::new(None);

unsafe extern "C" fn mock_malloc(size: usize, align: u32) -> *mut c_void {
    let a = (align as usize).max(8).next_power_of_two();
    let layout = Layout::from_size_align(size.max(1), a).unwrap();
    let p = alloc(layout);
    MOCK_ALLOCS.lock().unwrap().get_or_insert_with(HashMap::new).insert(p as usize, layout);
    p as *mut c_void
}

unsafe extern "C" fn mock_realloc(orig: *mut c_void, new_size: usize, align: u32) -> *mut c_void {
    if orig.is_null() {
        return mock_malloc(new_size, align);
    }
    let mut map = MOCK_ALLOCS.lock().unwrap();
    let map = map.get_or_insert_with(HashMap::new);
    let old_layout = map.remove(&(orig as usize)).expect("realloc unknown ptr");
    let new_p = realloc(orig as *mut u8, old_layout, new_size.max(1));
    let new_layout = Layout::from_size_align(new_size.max(1), old_layout.align()).unwrap();
    map.insert(new_p as usize, new_layout);
    new_p as *mut c_void
}

unsafe extern "C" fn mock_free(orig: *mut c_void) {
    if orig.is_null() {
        return;
    }
    let mut map = MOCK_ALLOCS.lock().unwrap();
    let layout = map.as_mut().unwrap().remove(&(orig as usize)).expect("free unknown ptr");
    dealloc(orig as *mut u8, layout);
}

#[test]
fn test_fmemory_wrappers_ue_fstring_and_tarray_growth() {
    let g = EngineGlobals {
        fmemory_malloc: mock_malloc as *const () as usize,
        fmemory_realloc: mock_realloc as *const () as usize,
        fmemory_free: mock_free as *const () as usize,
        ..Default::default()
    };
    let mem = FMemory::from_globals(&g);
    assert!(mem.is_valid());

    unsafe {
        {
            let s = UeFString::from_str(mem, "Light Up The Town!").unwrap();
            assert_eq!(s.to_rust_string(), "Light Up The Town!");
        }
        let mut arr: TArray<u32> = TArray::default();
        for i in 0..10u32 {
            mem.tarray_push(&mut arr, i * 10).unwrap();
        }
        assert_eq!(arr.as_slice(), &[0, 10, 20, 30, 40, 50, 60, 70, 80, 90]);
        mem.free(arr.data as *mut c_void);
    }
    assert!(MOCK_ALLOCS.lock().unwrap().as_ref().unwrap().is_empty(), "zero FMemory leaks");
}

// --- Live MinHook test on real local x64 functions ---
static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());
static ORIG_PE_EXECUTIONS: AtomicU32 = AtomicU32::new(0);
static ORIG_TICK_EXECUTIONS: AtomicU32 = AtomicU32::new(0);
static CB_TICK_OBSERVED: AtomicU32 = AtomicU32::new(0);

#[inline(never)]
unsafe extern "C" fn dummy_process_event(obj: *mut c_void, func: *mut c_void, params: *mut c_void) {
    // Prevent identical-COMDAT folding & give MinHook >14 bytes of x64 instructions.
    let v = (obj as usize).wrapping_add(func as usize).wrapping_add(params as usize);
    core::hint::black_box(v);
    ORIG_PE_EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    // Optional nested re-entry trigger for testing MOD_CALL_FILTER panic containment.
    if obj as usize == 0xCAFE {
        dummy_process_event(0xCAFF as *mut c_void, func, params);
    }
}

#[inline(never)]
unsafe extern "C" fn dummy_game_engine_tick(engine: *mut c_void, delta: f32, idle: bool) {
    let v = (engine as usize).wrapping_add(delta.to_bits() as usize).wrapping_add(idle as usize);
    core::hint::black_box(v);
    ORIG_TICK_EXECUTIONS.fetch_add(1, Ordering::SeqCst);
}

fn pe_filter_cb(obj: *mut c_void, _func: *mut c_void, _params: *mut c_void) -> bool {
    if obj as usize == 0xDEAD {
        panic!("intentional test panic inside ProcessEvent callback");
    }
    obj as usize == 0xB10C // suppress when obj == 0xB10C
}

fn tick_observer_cb(_engine: *mut c_void, delta: f32, _idle: bool) {
    if delta > 0.0 {
        CB_TICK_OBSERVED.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn test_minhook_core_hooks_reentrancy_suppression_and_panic_catch() {
    let _hook_guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_callbacks_and_stats();
    ORIG_PE_EXECUTIONS.store(0, Ordering::SeqCst);
    ORIG_TICK_EXECUTIONS.store(0, Ordering::SeqCst);
    CB_TICK_OBSERVED.store(0, Ordering::SeqCst);

    let g = EngineGlobals {
        process_event: dummy_process_event as *const () as usize,
        ugameengine_tick: dummy_game_engine_tick as *const () as usize,
        ..Default::default()
    };

    register_process_event_callback(pe_filter_cb);
    register_tick_callback(tick_observer_cb);

    unsafe {
        install_core_hooks(&g).expect("install_core_hooks failed");

        // 1. Normal ProcessEvent -> passes through to original
        dummy_process_event(0x100 as *mut c_void, core::ptr::null_mut(), core::ptr::null_mut());
        assert_eq!(ORIG_PE_EXECUTIONS.load(Ordering::SeqCst), 1);

        // 2. Suppressed ProcessEvent (obj == 0xB10C) -> original skipped
        dummy_process_event(0xB10C as *mut c_void, core::ptr::null_mut(), core::ptr::null_mut());
        assert_eq!(ORIG_PE_EXECUTIONS.load(Ordering::SeqCst), 1);

        // 3. Mod-originated call via IN_MOD_CALL guard -> bypasses filter even for 0xB10C!
        with_mod_call_guard(|| {
            dummy_process_event(0xB10C as *mut c_void, core::ptr::null_mut(), core::ptr::null_mut());
        });
        assert_eq!(ORIG_PE_EXECUTIONS.load(Ordering::SeqCst), 2);

        // 4. Direct call_original_process_event -> runs original under IN_MOD_CALL
        call_original_process_event(0xB10C as *mut c_void, core::ptr::null_mut(), core::ptr::null_mut()).unwrap();
        assert_eq!(ORIG_PE_EXECUTIONS.load(Ordering::SeqCst), 3);

        // 5. Panicking callback -> caught cleanly by catch_unwind, original still runs
        dummy_process_event(0xDEAD as *mut c_void, core::ptr::null_mut(), core::ptr::null_mut());
        assert_eq!(lutt_ue5::hooks::callback_panic_count(), 1);
        assert_eq!(ORIG_PE_EXECUTIONS.load(Ordering::SeqCst), 4);

        // 6. UGameEngine::Tick -> original + callback + snapshot telemetry
        dummy_game_engine_tick(0x200 as *mut c_void, 0.016_667, false);
        assert_eq!(ORIG_TICK_EXECUTIONS.load(Ordering::SeqCst), 1);
        assert_eq!(CB_TICK_OBSERVED.load(Ordering::SeqCst), 1);

        let snap = engine_readiness_snapshot(&g);
        assert_eq!(snap.process_event_calls, 4); // 4 calls went through detour (step 4 called trampoline directly)
        assert_eq!(snap.tick_calls, 1);
        assert!((snap.last_delta_seconds - 0.016_667).abs() < 1e-6);

        remove_core_hooks().expect("remove_core_hooks failed");

        // 7. After removal, 0xB10C runs original directly and detour counters stop changing
        dummy_process_event(0xB10C as *mut c_void, core::ptr::null_mut(), core::ptr::null_mut());
        assert_eq!(ORIG_PE_EXECUTIONS.load(Ordering::SeqCst), 5);
        assert_eq!(hook_stats().0, 4);
    }
    clear_callbacks_and_stats();
}

#[test]
fn test_to_weak_allocates_serial_when_zero_and_invalidates_after_gc() {
    let mut obj_fresh: UObject = unsafe { zeroed() };
    obj_fresh.internal_index = 5;

    let mut obj_reuse: UObject = unsafe { zeroed() };
    obj_reuse.internal_index = 5;

    let mut chunk0: Vec<FUObjectItem> = (0..16).map(|_| unsafe { zeroed() }).collect();
    // Newly constructed UE 5.4.4 UObject starts with serial_number == 0!
    chunk0[5].object = &mut obj_fresh;
    chunk0[5].serial_number = 0;
    chunk0[5].flags = 0;

    let mut chunks = [chunk0.as_mut_ptr()];
    let mut arr: FUObjectArray = unsafe { zeroed() };
    arr.obj_objects.objects = chunks.as_mut_ptr();
    arr.obj_objects.num_elements = 16;
    arr.obj_objects.max_elements = 65536;
    arr.obj_objects.num_chunks = 1;
    arr.obj_objects.max_chunks = 1;

    unsafe {
        // 1. Lazily allocates a non-zero serial in the mod-private range (>= 0x4000_0001)
        let weak1 = obj_fresh.to_weak(&arr);
        assert!(!weak1.is_explicitly_null(), "fresh UObject with serial==0 must allocate non-zero weak ptr");
        assert_eq!(weak1.object_index, 5);
        assert!(weak1.object_serial_number >= 0x4000_0001);
        assert_eq!(chunk0[5].serial_number, weak1.object_serial_number);

        // 2. Second call is idempotent and returns the exact same serial
        let weak2 = obj_fresh.to_weak(&arr);
        assert_eq!(weak1, weak2);

        // 3. resolve_weak() returns Some(ptr) while object is live
        assert_eq!(arr.resolve_weak(weak1), Some(&mut obj_fresh as *mut UObject));

        // 4. Simulate GC destruction / slot zeroing -> resolve_weak() MUST return None
        chunk0[5].object = core::ptr::null_mut();
        chunk0[5].serial_number = 0;
        assert_eq!(arr.resolve_weak(weak1), None);

        // 5. Simulate slot reuse by a brand-new UObject -> old weak ptr MUST STILL return None
        chunk0[5].object = &mut obj_reuse;
        chunk0[5].serial_number = 0;
        assert_eq!(arr.resolve_weak(weak1), None);
        let weak_new = obj_reuse.to_weak(&arr);
        assert_ne!(weak_new.object_serial_number, weak1.object_serial_number);
        assert_eq!(arr.resolve_weak(weak_new), Some(&mut obj_reuse as *mut UObject));
        assert_eq!(arr.resolve_weak(weak1), None);

        // 6. Garbage/Unreachable object returns FWeakObjectPtr::INVALID
        chunk0[5].flags |= internal_flags::GARBAGE;
        assert_eq!(obj_reuse.to_weak(&arr), FWeakObjectPtr::INVALID);
        assert_eq!(arr.resolve_weak(weak_new), None);
    }
}

#[test]
fn test_find_function_on_class_walks_implemented_interfaces() {
    let mut block0 = vec![0u8; 256];
    let write_name = |buf: &mut [u8], off_units: usize, s: &str| -> FName {
        let byte_off = off_units * 2;
        let hdr = FNameEntryHeader::pack(false, 1, s.len());
        buf[byte_off..byte_off + 2].copy_from_slice(&hdr.raw.to_le_bytes());
        buf[byte_off + 2..byte_off + 2 + s.len()].copy_from_slice(s.as_bytes());
        FName { comparison_index: off_units as u32, number: 0 }
    };
    let n_rebuild = write_name(&mut block0, 1, "RequestRebuildControlMappings");

    let mut pool: FNamePool = unsafe { zeroed() };
    pool.blocks[0] = block0.as_mut_ptr();

    let mut ufunc: UFunction = unsafe { zeroed() };
    ufunc.base.base.base.name_private = n_rebuild;
    ufunc.parms_size = 2;

    let mut iface_cls: UClass = unsafe { zeroed() };
    iface_cls.base.children = &mut ufunc as *mut UFunction as *mut UField;

    let mut iface_entries = [FImplementedInterface {
        class: &mut iface_cls,
        pointer_offset: 0x28,
        b_implemented_by_k2: 0,
        _pad_0d: [0; 3],
    }];

    let mut subsystem_cls: UClass = unsafe { zeroed() };
    subsystem_cls.interfaces = TArray {
        data: iface_entries.as_mut_ptr(),
        num: 1,
        max: 1,
    };

    unsafe {
        // Plain find_function only walks super_struct -> misses UInterface method
        assert_eq!(find_function(&subsystem_cls.base, &pool, "RequestRebuildControlMappings"), None);
        // find_function_on_class walks UClass::interfaces -> finds it!
        assert_eq!(
            find_function_on_class(&subsystem_cls, &pool, "RequestRebuildControlMappings"),
            Some(&mut ufunc as *mut UFunction)
        );
    }
}

// ============================================================================
// ABA slot-reuse, RF_BeginDestroyed/RF_FinishDestroyed, AOB fail-closed,
// and FFI panic-containment tests
// ============================================================================

#[test]
fn t5_uobject_aba_slot_reuse_and_begin_finish_destroyed_guards() {
    let mut chunk0: Vec<FUObjectItem> = (0..32).map(|_| unsafe { zeroed() }).collect();
    let mut chunks = [chunk0.as_mut_ptr()];
    let mut arr: FUObjectArray = unsafe { zeroed() };
    arr.obj_objects.objects = chunks.as_mut_ptr();
    arr.obj_objects.num_elements = 32;
    arr.obj_objects.max_elements = 65536;
    arr.obj_objects.num_chunks = 1;
    arr.obj_objects.max_chunks = 1;

    // 1. 128 rapid ABA slot-reuse cycles at the same InternalIndex (slot 7)
    let mut prior_weaks: Vec<FWeakObjectPtr> = Vec::with_capacity(128);
    let mut objs: Vec<UObject> = (0..128)
        .map(|_| {
            let mut o: UObject = unsafe { zeroed() };
            o.internal_index = 7;
            o
        })
        .collect();

    unsafe {
        for i in 0..128 {
            chunk0[7].object = &mut objs[i];
            // Alternate between lazy serial==0 CAS allocation and UE-assigned monotonic serials
            chunk0[7].serial_number = if i % 2 == 0 { 0 } else { 100 + i as i32 };
            chunk0[7].flags = internal_flags::NATIVE;

            let w = objs[i].to_weak(&arr);
            assert!(!w.is_explicitly_null());
            assert_eq!(arr.resolve_weak(w), Some(&mut objs[i] as *mut UObject));
            assert_eq!(arr.get_object(7), Some(&mut objs[i] as *mut UObject));

            // Every previously issued weak pointer for slot 7 MUST fail resolution (zero ABA!)
            for old in &prior_weaks {
                assert_eq!(arr.resolve_weak(*old), None, "ABA hit on slot 7 cycle {i}");
            }
            prior_weaks.push(w);

            // Simulate GC teardown clearing the slot before next reuse
            chunk0[7].object = core::ptr::null_mut();
            chunk0[7].serial_number = 0;
            assert_eq!(arr.resolve_weak(w), None);
            assert_eq!(arr.get_object(7), None);
        }

        // 2. RF_BeginDestroyed (0x8000) and RF_FinishDestroyed (0x10000) guards
        let mut live: UObject = zeroed();
        live.internal_index = 9;
        chunk0[9].object = &mut live;
        chunk0[9].serial_number = 0;
        chunk0[9].flags = internal_flags::NATIVE;

        let weak_live = live.to_weak(&arr);
        assert!(!weak_live.is_explicitly_null());
        assert_eq!(arr.resolve_weak(weak_live), Some(&mut live as *mut UObject));
        assert_eq!(arr.get_object(9), Some(&mut live as *mut UObject));

        // Mark RF_BeginDestroyed -> all accessors MUST reject immediately!
        live.object_flags = object_flags::RF_BEGIN_DESTROYED;
        assert_eq!(live.to_weak(&arr), FWeakObjectPtr::INVALID);
        assert_eq!(arr.get_object(9), None);
        assert_eq!(arr.resolve_weak(weak_live), None);
        assert!(!arr.add_to_root(&mut live));

        // Mark RF_FinishDestroyed only -> all accessors MUST reject immediately!
        live.object_flags = object_flags::RF_FINISH_DESTROYED;
        assert_eq!(live.to_weak(&arr), FWeakObjectPtr::INVALID);
        assert_eq!(arr.get_object(9), None);
        assert_eq!(arr.resolve_weak(weak_live), None);
        assert!(!arr.add_to_root(&mut live));

        // Mark BOTH RF_BeginDestroyed | RF_FinishDestroyed -> rejected
        live.object_flags = object_flags::RF_DESTROYED_MASK;
        assert_eq!(live.to_weak(&arr), FWeakObjectPtr::INVALID);
        assert_eq!(arr.get_object(9), None);
        assert_eq!(arr.resolve_weak(weak_live), None);

        // Fresh dying object with serial == 0 must NOT even allocate a serial number
        let mut dying: UObject = zeroed();
        dying.internal_index = 10;
        dying.object_flags = object_flags::RF_BEGIN_DESTROYED;
        chunk0[10].object = &mut dying;
        chunk0[10].serial_number = 0;
        assert_eq!(dying.to_weak(&arr), FWeakObjectPtr::INVALID);
        assert_eq!(chunk0[10].serial_number, 0, "to_weak must not CAS-allocate serial on dying object");

        // UNREACHABLE flag also rejected on all paths
        live.object_flags = 0;
        chunk0[9].flags = internal_flags::UNREACHABLE;
        assert_eq!(live.to_weak(&arr), FWeakObjectPtr::INVALID);
        assert_eq!(arr.get_object(9), None);
        assert_eq!(arr.resolve_weak(weak_live), None);
        assert!(!arr.add_to_root(&mut live));

        // Out-of-bounds indices return None cleanly
        assert_eq!(arr.get_object(-1), None);
        assert_eq!(arr.get_object(32), None);
        assert_eq!(arr.resolve_weak(FWeakObjectPtr { object_index: -1, object_serial_number: 1 }), None);
        assert_eq!(arr.resolve_weak(FWeakObjectPtr { object_index: 99999, object_serial_number: 1 }), None);
    }
}

#[test]
fn t5_aob_partial_miss_fails_closed_zero_va_and_blocks_core_hooks() {
    // Build a synthetic .text containing ONLY UGameEngine::Tick and a non-critical symbol,
    // leaving ProcessEvent, GUObjectArray, FNamePool, GWorld, GMalloc, StaticFindObjectFastSafe missing!
    let mut text = vec![0x90u8; 0x400];
    let tick_bytes = [0x40, 0x55, 0x53, 0x57, 0x41, 0x54, 0x41, 0x57];
    text[0x50..0x58].copy_from_slice(&tick_bytes);
    // Out-of-image RIP displacement (+0x2000_0000 > image_size 0x10_0000) -> must fail closed as miss!
    text[0x100..0x103].copy_from_slice(&[0x48, 0x8B, 0x0D]);
    text[0x103..0x107].copy_from_slice(&(0x2000_0000i32).to_le_bytes());

    let specs = [
        AobSpec {
            slot: SymbolSlot::UGameEngineTick,
            name: "UGameEngine::Tick",
            expected_rva: 0x1050,
            mode: ResolveMode::Direct(0),
            pattern: "40 55 53 57 41 54 41 57",
        },
        AobSpec {
            slot: SymbolSlot::ProcessEvent,
            name: "UObject::ProcessEvent",
            expected_rva: 0x012d_0920,
            mode: ResolveMode::Direct(0),
            pattern: "DE AD BE EF 00 11 22 33",
        },
        AobSpec {
            slot: SymbolSlot::GUObjectArray,
            name: "GUObjectArray",
            expected_rva: 0x084c_1ed0,
            mode: ResolveMode::Direct(0),
            pattern: "AA BB CC DD EE FF 01 02",
        },
        AobSpec {
            slot: SymbolSlot::FNamePool,
            name: "FNamePool",
            expected_rva: 0x0840_b100,
            mode: ResolveMode::Direct(0),
            pattern: "11 22 33 44 55 66 77 88",
        },
        AobSpec {
            slot: SymbolSlot::GWorld,
            name: "GWorld",
            expected_rva: 0x0864_2030,
            mode: ResolveMode::RipRelative { rip_off: 0, disp_off: 3, insn_len: 7 },
            pattern: "48 8B 0D ?? ?? ?? ??",
        },
        AobSpec {
            slot: SymbolSlot::GMalloc,
            name: "GMalloc",
            expected_rva: 0x083a_8fc0,
            mode: ResolveMode::Direct(0),
            pattern: "FE ED FA CE 12 34 56 78",
        },
        AobSpec {
            slot: SymbolSlot::StaticFindObjectFastSafe,
            name: "StaticFindObjectFastSafe",
            expected_rva: 0x012f_e880,
            mode: ResolveMode::Direct(0),
            pattern: "BA AD F0 0D 99 88 77 66",
        },
        AobSpec {
            slot: SymbolSlot::CommonActionWidgetSetInputAction,
            name: "UCommonActionWidget::SetInputAction",
            expected_rva: 0x0475_2660,
            mode: ResolveMode::Direct(0),
            pattern: "01 02 03 04 05 06 07 08",
        },
    ];

    let base = 0x1_4000_0000usize;
    let (globals, report) = scan_specs_in_text(base, 0x10_0000, 0x1000, &text, &specs).unwrap();
    assert_eq!(report.hits, 1);
    assert_eq!(globals.ugameengine_tick, base + 0x1050);

    // Every missed symbol MUST resolve to 0 (NO stale expected_rva fallback!)
    assert_eq!(globals.process_event, 0);
    assert_eq!(globals.guobject_array, 0);
    assert_eq!(globals.fname_pool, 0);
    assert_eq!(globals.gworld, 0, "out-of-image RIP target must fail closed to 0");
    assert_eq!(globals.gmalloc, 0);
    assert_eq!(globals.static_find_object_fast_safe, 0);
    assert_eq!(globals.common_action_widget_set_input_action, 0);

    for entry in &report.entries[1..] {
        assert!(!entry.matched_aob);
        assert_eq!(entry.resolved_rva, 0);
        assert_eq!(entry.va, 0);
    }

    // critical_misses() returns ONLY the 6 critical misses (excluding non-critical CommonActionWidget)
    let crit = report.critical_misses();
    assert_eq!(
        crit,
        vec![
            "UObject::ProcessEvent",
            "GUObjectArray",
            "FNamePool",
            "GWorld",
            "GMalloc",
            "StaticFindObjectFastSafe",
        ]
    );
    assert!(is_critical_symbol_name("GNames"));
    assert!(is_critical_symbol_name("ProcessEvent"));
    assert!(!is_critical_symbol_name("UCommonActionWidget::SetInputAction"));

    // install_core_hooks MUST fail closed when process_event == 0 (never patches invalid VA!)
    let _hook_guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let err = unsafe { install_core_hooks(&globals) }.expect_err("must refuse install when ProcessEvent == 0");
    assert!(err.contains("VA is 0"));

    // Also refuse when tick == 0
    let mut pe_only = EngineGlobals::default();
    pe_only.process_event = dummy_process_event as *const () as usize;
    assert!(unsafe { install_core_hooks(&pe_only) }.is_err());
}

fn panicking_tick_cb(_engine: *mut c_void, delta: f32, _idle: bool) {
    if delta < 0.0 {
        panic!("intentional tick callback panic");
    }
}

fn panicking_mod_filter(_obj: *mut c_void, _func: *mut c_void, _params: *mut c_void) -> bool {
    panic!("intentional mod-call filter panic");
}

#[test]
fn t5_ffi_detour_panic_containment_tick_and_mod_call_filter() {
    let _hook_guard = HOOK_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_callbacks_and_stats();
    let g = EngineGlobals {
        process_event: dummy_process_event as *const () as usize,
        ugameengine_tick: dummy_game_engine_tick as *const () as usize,
        ..Default::default()
    };
    register_tick_callback(panicking_tick_cb);

    unsafe {
        install_core_hooks(&g).expect("install_core_hooks");

        // Panicking tick callback is caught cleanly inside tick_detour (zero FFI unwind UB)
        dummy_game_engine_tick(0x300 as *mut c_void, -1.0, false);
        assert_eq!(lutt_ue5::hooks::callback_panic_count(), 1);

        // Trigger nested ProcessEvent (0xCAFE -> 0xCAFF) inside invoke_process_event_with_filter
        // so process_event_detour executes panicking_mod_filter under IN_MOD_CALL and catches it!
        let prev_pe = ORIG_PE_EXECUTIONS.load(Ordering::SeqCst);
        invoke_process_event_with_filter(
            &g,
            0xCAFE as *mut c_void,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            panicking_mod_filter,
        )
        .expect("invoke_process_event_with_filter");
        assert_eq!(lutt_ue5::hooks::callback_panic_count(), 2);
        assert_eq!(ORIG_PE_EXECUTIONS.load(Ordering::SeqCst), prev_pe + 2);

        remove_core_hooks().expect("remove_core_hooks");
    }
    clear_callbacks_and_stats();
}
